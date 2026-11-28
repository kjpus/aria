//! Platform-native encryption for sensitive user credentials stored in SQLite
//! (such as UI-entered AI API keys).
//!
//! - **Windows**: Win32 DPAPI (`CryptProtectData` / `CryptUnprotectData`), bound to
//!   the current Windows user account (`dpapi:v1:<base64>`).
//! - **Android**: Android Keystore hardware-backed AES-256-GCM via registered JNI
//!   hooks (`akstore:v1:<base64>`), with automatic fallback to `ring` AES-256-GCM.
//! - **macOS / Linux (and fallback)**: `ring` AES-256-GCM (`aead:v1:<base64>`) using
//!   a randomly generated 256-bit key stored in an app-private `0600` keyfile
//!   alongside the SQLite database.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};

const DPAPI_PREFIX: &str = "dpapi:v1:";
const ANDROID_KEYSTORE_PREFIX: &str = "akstore:v1:";
const AEAD_PREFIX: &str = "aead:v1:";
const SECRET_AAD: &[u8] = b"aria:ai_notes_api_key:v1";
const KEYFILE_NAME: &str = ".aria_secret.key";

pub type PlatformEncryptFn = fn(&str) -> Result<String, String>;
pub type PlatformDecryptFn = fn(&str) -> Result<String, String>;

struct PlatformCipherHooks {
    encrypt: PlatformEncryptFn,
    decrypt: PlatformDecryptFn,
}

static PLATFORM_CIPHER: OnceLock<PlatformCipherHooks> = OnceLock::new();

/// Registers a platform-native cipher (used on Android to bridge into Android Keystore).
pub fn register_platform_secret_cipher(encrypt: PlatformEncryptFn, decrypt: PlatformDecryptFn) {
    let _ = PLATFORM_CIPHER.set(PlatformCipherHooks { encrypt, decrypt });
}

pub fn is_encrypted_envelope(stored: &str) -> bool {
    stored.starts_with(DPAPI_PREFIX)
        || stored.starts_with(ANDROID_KEYSTORE_PREFIX)
        || stored.starts_with(AEAD_PREFIX)
}

pub fn encrypt_secret(db_path: &Path, plaintext: &str) -> Result<String, String> {
    if let Some(hooks) = PLATFORM_CIPHER.get() {
        match (hooks.encrypt)(plaintext) {
            Ok(envelope) => return Ok(envelope),
            Err(err) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Storage,
                    aria_domain::DiagnosticLogLevel::Warn,
                    format!("Platform keystore encryption failed ({err}); falling back to AES-256-GCM"),
                    None,
                );
                return aead_encrypt(db_path, plaintext);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = db_path;
        dpapi_encrypt(plaintext)
    }

    #[cfg(not(target_os = "windows"))]
    {
        aead_encrypt(db_path, plaintext)
    }
}

pub fn decrypt_secret(db_path: &Path, stored: &str) -> Result<String, String> {
    if stored.starts_with(ANDROID_KEYSTORE_PREFIX) {
        let hooks = PLATFORM_CIPHER.get().ok_or_else(|| {
            "Android Keystore cipher is not registered; cannot decrypt secret.".to_string()
        })?;
        return (hooks.decrypt)(stored);
    }

    if stored.starts_with(DPAPI_PREFIX) {
        #[cfg(target_os = "windows")]
        {
            return dpapi_decrypt(stored);
        }
        #[cfg(not(target_os = "windows"))]
        {
            return Err("DPAPI-encrypted secret cannot be decrypted on this platform.".to_string());
        }
    }

    if stored.starts_with(AEAD_PREFIX) {
        return aead_decrypt(db_path, stored);
    }

    // Legacy plaintext stored before encryption was introduced.
    Ok(stored.to_string())
}

#[cfg(target_os = "windows")]
fn dpapi_encrypt(plaintext: &str) -> Result<String, String> {
    use std::ptr;

    #[repr(C)]
    struct CryptIntegerBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const CryptIntegerBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut std::ffi::c_void,
            p_prompt_struct: *mut std::ffi::c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;

    let mut input_bytes = plaintext.as_bytes().to_vec();
    let mut entropy_bytes = SECRET_AAD.to_vec();

    let data_in = CryptIntegerBlob {
        cb_data: u32::try_from(input_bytes.len())
            .map_err(|_| "Secret exceeds DPAPI length limit.".to_string())?,
        pb_data: input_bytes.as_mut_ptr(),
    };
    let entropy = CryptIntegerBlob {
        cb_data: u32::try_from(entropy_bytes.len())
            .map_err(|_| "Entropy exceeds DPAPI length limit.".to_string())?,
        pb_data: entropy_bytes.as_mut_ptr(),
    };
    let mut data_out = CryptIntegerBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &data_in,
            ptr::null(),
            &entropy,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };

    if ok == 0 || data_out.pb_data.is_null() {
        return Err("Windows DPAPI CryptProtectData failed.".to_string());
    }

    let encrypted = unsafe {
        let slice = std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize);
        let vec = slice.to_vec();
        LocalFree(data_out.pb_data.cast());
        vec
    };

    Ok(format!("{DPAPI_PREFIX}{}", BASE64.encode(encrypted)))
}

#[cfg(target_os = "windows")]
fn dpapi_decrypt(envelope: &str) -> Result<String, String> {
    use std::ptr;

    #[repr(C)]
    struct CryptIntegerBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptUnprotectData(
            p_data_in: *const CryptIntegerBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut std::ffi::c_void,
            p_prompt_struct: *mut std::ffi::c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;

    let encoded = envelope
        .strip_prefix(DPAPI_PREFIX)
        .ok_or_else(|| "Invalid DPAPI envelope prefix.".to_string())?;
    let mut cipher_bytes = BASE64
        .decode(encoded.trim())
        .map_err(|e| format!("Invalid DPAPI base64 payload: {e}"))?;
    let mut entropy_bytes = SECRET_AAD.to_vec();

    let data_in = CryptIntegerBlob {
        cb_data: u32::try_from(cipher_bytes.len())
            .map_err(|_| "Ciphertext exceeds DPAPI length limit.".to_string())?,
        pb_data: cipher_bytes.as_mut_ptr(),
    };
    let entropy = CryptIntegerBlob {
        cb_data: u32::try_from(entropy_bytes.len())
            .map_err(|_| "Entropy exceeds DPAPI length limit.".to_string())?,
        pb_data: entropy_bytes.as_mut_ptr(),
    };
    let mut data_out = CryptIntegerBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            ptr::null_mut(),
            &entropy,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };

    if ok == 0 || data_out.pb_data.is_null() {
        return Err("Windows DPAPI CryptUnprotectData failed.".to_string());
    }

    let decrypted = unsafe {
        let slice = std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize);
        let vec = slice.to_vec();
        LocalFree(data_out.pb_data.cast());
        vec
    };

    String::from_utf8(decrypted).map_err(|e| format!("Decrypted secret is not valid UTF-8: {e}"))
}

fn load_or_create_aead_key(db_path: &Path) -> Result<[u8; 32], String> {
    let dir = db_path
        .parent()
        .ok_or_else(|| "Missing database parent directory for keyfile.".to_string())?;
    let key_path = dir.join(KEYFILE_NAME);

    if key_path.exists() {
        let raw = fs::read(&key_path)
            .map_err(|e| format!("Failed reading secret keyfile: {e}"))?;
        if raw.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&raw);
            return Ok(key);
        }
    }

    let rng = SystemRandom::new();
    let mut key = [0u8; 32];
    rng.fill(&mut key)
        .map_err(|_| "Failed generating random 256-bit secret key.".to_string())?;

    fs::create_dir_all(dir).map_err(|e| format!("Failed creating keyfile directory: {e}"))?;
    fs::write(&key_path, key).map_err(|e| format!("Failed writing secret keyfile: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
    }

    Ok(key)
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn aead_encrypt(db_path: &Path, plaintext: &str) -> Result<String, String> {
    let raw_key = load_or_create_aead_key(db_path)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &raw_key)
        .map_err(|_| "Failed initializing AES-256-GCM key.".to_string())?;
    let key = LessSafeKey::new(unbound);

    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut nonce_bytes)
        .map_err(|_| "Failed generating AES-GCM nonce.".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut in_out = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(nonce, Aad::from(SECRET_AAD), &mut in_out)
        .map_err(|_| "AES-256-GCM encryption failed.".to_string())?;

    let mut payload = Vec::with_capacity(NONCE_LEN + in_out.len());
    payload.extend_from_slice(&nonce_bytes);
    payload.extend_from_slice(&in_out);
    Ok(format!("{AEAD_PREFIX}{}", BASE64.encode(payload)))
}

fn aead_decrypt(db_path: &Path, envelope: &str) -> Result<String, String> {
    let encoded = envelope
        .strip_prefix(AEAD_PREFIX)
        .ok_or_else(|| "Invalid AEAD envelope prefix.".to_string())?;
    let payload = BASE64
        .decode(encoded.trim())
        .map_err(|e| format!("Invalid AEAD base64 payload: {e}"))?;
    if payload.len() <= NONCE_LEN {
        return Err("Encrypted AEAD payload is truncated.".to_string());
    }

    let raw_key = load_or_create_aead_key(db_path)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &raw_key)
        .map_err(|_| "Failed initializing AES-256-GCM key.".to_string())?;
    let key = LessSafeKey::new(unbound);

    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&payload[..NONCE_LEN]);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut cipher_and_tag = payload[NONCE_LEN..].to_vec();
    let plain = key
        .open_in_place(nonce, Aad::from(SECRET_AAD), &mut cipher_and_tag)
        .map_err(|_| "AES-256-GCM decryption failed (tampered or wrong key).".to_string())?;

    String::from_utf8(plain.to_vec())
        .map_err(|e| format!("Decrypted secret is not valid UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_encrypt_and_decrypt_round_trip() {
        let dir = std::env::temp_dir().join(format!("aria-secret-aead-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let db_path = dir.join("aria.sqlite3");

        let secret = "AIzaSy-test-secret-key-987654321";
        let envelope = aead_encrypt(&db_path, secret).expect("aead encrypt");
        assert!(envelope.starts_with(AEAD_PREFIX));
        assert!(!envelope.contains(secret));

        let restored = aead_decrypt(&db_path, &envelope).expect("aead decrypt");
        assert_eq!(restored, secret);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn platform_encrypt_and_decrypt_round_trip_never_stores_plaintext() {
        let dir = std::env::temp_dir().join(format!("aria-secret-plat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let db_path = dir.join("aria.sqlite3");

        let secret = "AIzaSy-platform-secret-123456";
        let envelope = encrypt_secret(&db_path, secret).expect("encrypt");
        assert!(is_encrypted_envelope(&envelope));
        assert!(!envelope.contains(secret));

        let restored = decrypt_secret(&db_path, &envelope).expect("decrypt");
        assert_eq!(restored, secret);

        let _ = fs::remove_dir_all(&dir);
    }
}
