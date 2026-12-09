#[cfg(target_os = "android")]
use std::sync::Arc;

#[cfg(target_os = "android")]
use aria_app_core::AppCore;
#[cfg(target_os = "android")]
use crate::{get_main_runtime, try_get_or_init_app_core};
#[cfg(target_os = "android")]
use jni::{
    objects::{JClass, JObject, JString},
    sys::{jint, jlong, jstring},
    JNIEnv,
};

#[cfg(target_os = "android")]
fn log_jni_error(fn_name: &str, message: &str) {
    eprintln!("[auto_jni] {fn_name}: {message}");
    aria_domain::log_diagnostic(
        aria_domain::DiagnosticSubsystem::General,
        aria_domain::DiagnosticLogLevel::Error,
        format!("{fn_name}: {message}"),
        None,
    );
}

#[cfg(target_os = "android")]
fn try_core(fn_name: &str) -> Option<Arc<AppCore>> {
    match try_get_or_init_app_core() {
        Ok(core) => Some(core),
        Err(err) => {
            log_jni_error(fn_name, &format!("AppCore unavailable: {err}"));
            None
        }
    }
}

#[cfg(target_os = "android")]
fn jni_guard_void<F: FnOnce()>(fn_name: &str, f: F) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown panic");
        log_jni_error(fn_name, &format!("caught panic: {msg}"));
    }
}

#[cfg(target_os = "android")]
fn jni_guard_jstring<F: FnOnce() -> jstring>(fn_name: &str, f: F) -> jstring {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            log_jni_error(fn_name, &format!("caught panic: {msg}"));
            std::ptr::null_mut()
        }
    }
}

#[cfg(target_os = "android")]
fn json_or_empty_array<T: serde::Serialize>(env: &JNIEnv, value: &T) -> jstring {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "[]".into());
    match env.new_string(json) {
        Ok(js) => js.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg(target_os = "android")]
fn empty_json_array(env: &JNIEnv) -> jstring {
    match env.new_string("[]") {
        Ok(js) => js.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoEnsureAppCore(
    mut env: JNIEnv,
    _class: JClass,
    context: JObject,
) {
    jni_guard_void("nativeAutoEnsureAppCore", || {
        crate::register_android_storage_dirs(&mut env, &context);
        aria_app_core::register_android_context(&mut env, &context);
        crate::android_secret_cipher::register_android_secret_cipher(&mut env, &context);
        let _ = try_core("nativeAutoEnsureAppCore");
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetQueue(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetQueue", || {
        let Some(core) = try_core("nativeAutoGetQueue") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_queue().await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetAlbums(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetAlbums", || {
        let Some(core) = try_core("nativeAutoGetAlbums") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_albums().await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetAlbumTracks(
    mut env: JNIEnv,
    _class: JClass,
    album_id: JString,
) -> jstring {
    jni_guard_jstring("nativeAutoGetAlbumTracks", || {
        let id_str: String = match env.get_string(&album_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return empty_json_array(&env);
            }
        };
        let Some(core) = try_core("nativeAutoGetAlbumTracks") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_album_tracks(&id_str).await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetPlaylists(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetPlaylists", || {
        let Some(core) = try_core("nativeAutoGetPlaylists") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_playlists().await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetPlaylistTracks(
    mut env: JNIEnv,
    _class: JClass,
    playlist_id: JString,
) -> jstring {
    jni_guard_jstring("nativeAutoGetPlaylistTracks", || {
        let id_str: String = match env.get_string(&playlist_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return empty_json_array(&env);
            }
        };
        let Some(core) = try_core("nativeAutoGetPlaylistTracks") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_playlist_tracks(&id_str).await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetComposers(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetComposers", || {
        let Some(core) = try_core("nativeAutoGetComposers") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_composers().await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetComposerAlbums(
    mut env: JNIEnv,
    _class: JClass,
    composer: JString,
) -> jstring {
    jni_guard_jstring("nativeAutoGetComposerAlbums", || {
        let comp_str: String = match env.get_string(&composer) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return empty_json_array(&env);
            }
        };
        let Some(core) = try_core("nativeAutoGetComposerAlbums") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_composer_albums(&comp_str).await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlay(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoPlay", || {
        let Some(core) = try_core("nativeAutoPlay") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.play().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPause(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoPause", || {
        let Some(core) = try_core("nativeAutoPause") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.pause().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayPause(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoPlayPause", || {
        let Some(core) = try_core("nativeAutoPlayPause") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let snapshot = core.playback_snapshot().await;
            if snapshot.status == aria_domain::PlaybackStatus::Playing {
                let _ = core.pause().await;
            } else {
                let _ = core.play().await;
            }
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoNext(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoNext", || {
        let Some(core) = try_core("nativeAutoNext") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.next_track().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPrevious(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoPrevious", || {
        let Some(core) = try_core("nativeAutoPrevious") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.previous_track().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoStop(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoStop", || {
        let Some(core) = try_core("nativeAutoStop") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.stop().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoSeekTo(
    _env: JNIEnv,
    _class: JClass,
    position_ms: jlong,
) {
    jni_guard_void("nativeAutoSeekTo", || {
        let Some(core) = try_core("nativeAutoSeekTo") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.seek(position_ms.max(0) as u64).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayQueueIndex(
    _env: JNIEnv,
    _class: JClass,
    index: jint,
) {
    jni_guard_void("nativeAutoPlayQueueIndex", || {
        let Some(core) = try_core("nativeAutoPlayQueueIndex") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_queue_index(index.max(0) as usize).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayAlbum(
    mut env: JNIEnv,
    _class: JClass,
    album_id: JString,
) {
    jni_guard_void("nativeAutoPlayAlbum", || {
        let id_str: String = match env.get_string(&album_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let Some(core) = try_core("nativeAutoPlayAlbum") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_album(&id_str).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayPlaylist(
    mut env: JNIEnv,
    _class: JClass,
    playlist_id: JString,
) {
    jni_guard_void("nativeAutoPlayPlaylist", || {
        let id_str: String = match env.get_string(&playlist_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let Some(core) = try_core("nativeAutoPlayPlaylist") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_playlist(&id_str).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayTrack(
    mut env: JNIEnv,
    _class: JClass,
    track_id: JString,
    album_id: JString,
) {
    jni_guard_void("nativeAutoPlayTrack", || {
        let t_id: String = match env.get_string(&track_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let alb_id_opt: Option<String> = if album_id.is_null() {
            None
        } else {
            env.get_string(&album_id).ok().map(|s| s.into())
        };

        let Some(core) = try_core("nativeAutoPlayTrack") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_track(&t_id, alb_id_opt.as_deref()).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayFromSearch(
    mut env: JNIEnv,
    _class: JClass,
    query: JString,
) {
    jni_guard_void("nativeAutoPlayFromSearch", || {
        let q_str: String = match env.get_string(&query) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let Some(core) = try_core("nativeAutoPlayFromSearch") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_from_search(&q_str).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetRecent(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetRecent", || {
        let Some(core) = try_core("nativeAutoGetRecent") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_get_recent().await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoSearch(
    mut env: JNIEnv,
    _class: JClass,
    query: JString,
) -> jstring {
    jni_guard_jstring("nativeAutoSearch", || {
        let q_str: String = match env.get_string(&query) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return empty_json_array(&env);
            }
        };
        let Some(core) = try_core("nativeAutoSearch") else {
            return empty_json_array(&env);
        };
        let rt = get_main_runtime();
        let items = rt.block_on(async move { core.auto_search(&q_str).await });
        json_or_empty_array(&env, &items)
    })
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoShuffleQueue(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoShuffleQueue", || {
        let Some(core) = try_core("nativeAutoShuffleQueue") else {
            return;
        };
        let rt = get_main_runtime();
        rt.block_on(async move {
            let _ = core.auto_shuffle_queue().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoRestoreQueueOrder(
    _env: JNIEnv,
    _class: JClass,
) {
    jni_guard_void("nativeAutoRestoreQueueOrder", || {
        let Some(core) = try_core("nativeAutoRestoreQueueOrder") else {
            return;
        };
        let rt = get_main_runtime();
        rt.block_on(async move {
            let _ = core.auto_restore_queue_order().await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoShufflePlaylist(
    mut env: JNIEnv,
    _class: JClass,
    playlist_id: JString,
) {
    jni_guard_void("nativeAutoShufflePlaylist", || {
        let id_str: String = match env.get_string(&playlist_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let Some(core) = try_core("nativeAutoShufflePlaylist") else {
            return;
        };
        let rt = get_main_runtime();
        rt.block_on(async move {
            let _ = core.auto_shuffle_playlist(&id_str).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayRandomTracks(
    _env: JNIEnv,
    _class: JClass,
    count: jint,
) {
    jni_guard_void("nativeAutoPlayRandomTracks", || {
        let Some(core) = try_core("nativeAutoPlayRandomTracks") else {
            return;
        };
        let rt = get_main_runtime();
        let limit = if count <= 0 {
            aria_app_core::automotive::AUTO_RANDOM_TRACK_COUNT
        } else {
            count as usize
        };
        rt.block_on(async move {
            let _ = core.auto_play_random_tracks(limit).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoPlayPlaylistTrack(
    mut env: JNIEnv,
    _class: JClass,
    playlist_id: JString,
    track_id: JString,
) {
    jni_guard_void("nativeAutoPlayPlaylistTrack", || {
        let pl_id: String = match env.get_string(&playlist_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let tr_id: String = match env.get_string(&track_id) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let Some(core) = try_core("nativeAutoPlayPlaylistTrack") else {
            return;
        };
        let rt = get_main_runtime();
        rt.spawn(async move {
            let _ = core.auto_play_playlist_track(&pl_id, &tr_id).await;
        });
    });
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeAutoGetNowPlaying(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    jni_guard_jstring("nativeAutoGetNowPlaying", || {
        let Some(core) = try_core("nativeAutoGetNowPlaying") else {
            return std::ptr::null_mut();
        };
        let rt = get_main_runtime();
        let info = rt.block_on(async move { core.auto_get_now_playing().await });
        match info {
            Some(info) => {
                let json = serde_json::to_string(&info).unwrap_or_else(|_| "{}".into());
                match env.new_string(json) {
                    Ok(js) => js.into_raw(),
                    Err(_) => std::ptr::null_mut(),
                }
            }
            None => std::ptr::null_mut(),
        }
    })
}
