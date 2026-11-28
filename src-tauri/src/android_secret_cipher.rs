//! Android JNI bridge into `com.aria.player.AriaSecretCipher` (Android Keystore
//! hardware-backed AES-256-GCM) for encrypting UI-entered API keys at rest.

use std::sync::OnceLock;

use jni::{
    objects::{GlobalRef, JClass, JObject, JString, JValue},
    JavaVM,
};

static KEYSTORE_VM: OnceLock<JavaVM> = OnceLock::new();
static KEYSTORE_CIPHER_CLASS: OnceLock<GlobalRef> = OnceLock::new();

pub fn register_android_secret_cipher(env: &mut jni::JNIEnv, context: &JObject) {
    if let Ok(vm) = env.get_java_vm() {
        let _ = KEYSTORE_VM.set(vm);
    }

    if KEYSTORE_CIPHER_CLASS.get().is_none() && !context.is_null() {
        if let Ok(class_loader_val) = env.call_method(
            context,
            "getClassLoader",
            "()Ljava/lang/ClassLoader;",
            &[],
        ) {
            if let Ok(class_loader) = class_loader_val.l() {
                if !class_loader.is_null() {
                    if let Ok(class_name) = env.new_string("com.aria.player.AriaSecretCipher") {
                        match env.call_method(
                            &class_loader,
                            "loadClass",
                            "(Ljava/lang/String;)Ljava/lang/Class;",
                            &[JValue::Object(&JObject::from(class_name))],
                        ) {
                            Ok(cls_val) => {
                                if let Ok(cls_obj) = cls_val.l() {
                                    if !cls_obj.is_null() {
                                        if let Ok(global) = env.new_global_ref(&cls_obj) {
                                            let _ = KEYSTORE_CIPHER_CLASS.set(global);
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                let _ = env.exception_clear();
                            }
                        }
                    }
                }
            }
        } else {
            let _ = env.exception_clear();
        }
    }

    if KEYSTORE_VM.get().is_some() && KEYSTORE_CIPHER_CLASS.get().is_some() {
        aria_app_core::register_platform_secret_cipher(
            android_keystore_encrypt,
            android_keystore_decrypt,
        );
    }
}

fn call_cipher_static_string_method(method: &str, arg: &str) -> Result<String, String> {
    let vm = KEYSTORE_VM
        .get()
        .ok_or_else(|| "Android JavaVM is not initialized.".to_string())?;
    let cls_ref = KEYSTORE_CIPHER_CLASS
        .get()
        .ok_or_else(|| "Android AriaSecretCipher class is not loaded.".to_string())?;

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed attaching JNI thread for Android Keystore: {e}"))?;

    let j_input = env
        .new_string(arg)
        .map_err(|e| format!("Failed creating JNI string: {e}"))?;
    let j_class = unsafe { JClass::from_raw(cls_ref.as_raw()) };

    let result = env.call_static_method(
        &j_class,
        method,
        "(Ljava/lang/String;)Ljava/lang/String;",
        &[JValue::Object(&JObject::from(j_input))],
    );

    match result {
        Ok(val) => {
            let obj = val
                .l()
                .map_err(|e| format!("Android Keystore {method} returned non-object: {e}"))?;
            if obj.is_null() {
                return Err(format!("Android Keystore {method} returned null."));
            }
            let j_str = JString::from(obj);
            let rust_str: String = env
                .get_string(&j_str)
                .map_err(|e| format!("Failed reading JNI string from {method}: {e}"))?
                .into();
            Ok(rust_str)
        }
        Err(err) => {
            let _ = env.exception_clear();
            Err(format!("Android Keystore {method} failed: {err}"))
        }
    }
}

fn android_keystore_encrypt(plaintext: &str) -> Result<String, String> {
    call_cipher_static_string_method("encrypt", plaintext)
}

fn android_keystore_decrypt(envelope: &str) -> Result<String, String> {
    call_cipher_static_string_method("decrypt", envelope)
}
