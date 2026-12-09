//! Safe Android app storage/cache directory resolution.
//!
//! Android processes launched by background services (e.g. `MediaBrowserServiceCompat`
//! before `MainActivity`/`WryActivity` starts) frequently inherit `HOME=/`, which is a
//! read-only filesystem. Calling `PathBuf::from(HOME).join("files")` then fails with
//! `PermissionDenied`/`EROFS` and prevents `AppDatabase::new_default()` from opening.
//!
//! Android JNI entrypoints register the real `Context.getFilesDir()` and
//! `Context.getCacheDir()` paths here; fallback resolution ignores `"/"` and empty values.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DEFAULT_ANDROID_DATA_ROOT: &str = "/data/data/com.aria.player";

static ANDROID_FILES_DIR: OnceLock<PathBuf> = OnceLock::new();
static ANDROID_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

fn is_usable_android_dir(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    !trimmed.is_empty() && trimmed != "/" && trimmed.starts_with('/')
}

pub fn set_android_app_dirs(files_dir: Option<PathBuf>, cache_dir: Option<PathBuf>) {
    if let Some(dir) = files_dir.filter(|p| is_usable_android_dir(p)) {
        let _ = ANDROID_FILES_DIR.set(dir);
    }
    if let Some(dir) = cache_dir.filter(|p| is_usable_android_dir(p)) {
        let _ = ANDROID_CACHE_DIR.set(dir);
    }
}

pub fn resolve_android_dir(
    registered: Option<&Path>,
    home: Option<&OsStr>,
    subdir: &str,
    fallback_root: &str,
) -> PathBuf {
    if let Some(dir) = registered.filter(|p| is_usable_android_dir(p)) {
        return dir.to_path_buf();
    }

    if let Some(home_dir) = home.map(Path::new).filter(|p| is_usable_android_dir(p)) {
        return home_dir.join(subdir);
    }

    PathBuf::from(fallback_root).join(subdir)
}

pub fn android_files_dir() -> PathBuf {
    let home = std::env::var_os("HOME");
    resolve_android_dir(
        ANDROID_FILES_DIR.get().map(PathBuf::as_path),
        home.as_deref(),
        "files",
        DEFAULT_ANDROID_DATA_ROOT,
    )
}

pub fn android_cache_dir() -> PathBuf {
    let home = std::env::var_os("HOME");
    resolve_android_dir(
        ANDROID_CACHE_DIR.get().map(PathBuf::as_path),
        home.as_deref(),
        "cache",
        DEFAULT_ANDROID_DATA_ROOT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_root_and_empty_home_on_android() {
        let root_home = OsStr::new("/");
        let empty_home = OsStr::new("");

        assert_eq!(
            resolve_android_dir(None, Some(root_home), "files", DEFAULT_ANDROID_DATA_ROOT),
            PathBuf::from("/data/data/com.aria.player/files")
        );
        assert_eq!(
            resolve_android_dir(None, Some(empty_home), "cache", DEFAULT_ANDROID_DATA_ROOT),
            PathBuf::from("/data/data/com.aria.player/cache")
        );
        assert_eq!(
            resolve_android_dir(None, None, "files", DEFAULT_ANDROID_DATA_ROOT),
            PathBuf::from("/data/data/com.aria.player/files")
        );
    }

    #[test]
    fn prefers_registered_android_context_dir_over_home() {
        let registered = Path::new("/data/user/10/com.aria.player/files");
        let home = OsStr::new("/data/user/0/com.aria.player");
        assert_eq!(
            resolve_android_dir(
                Some(registered),
                Some(home),
                "files",
                DEFAULT_ANDROID_DATA_ROOT
            ),
            PathBuf::from("/data/user/10/com.aria.player/files")
        );
    }

    #[test]
    fn uses_valid_home_when_unregistered() {
        let home = OsStr::new("/data/user/0/com.aria.player");
        assert_eq!(
            resolve_android_dir(None, Some(home), "cache", DEFAULT_ANDROID_DATA_ROOT),
            PathBuf::from("/data/user/0/com.aria.player/cache")
        );
    }
}
