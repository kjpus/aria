mod commands;
mod error;
#[cfg(target_os = "android")]
mod android_secret_cipher;
#[cfg(target_os = "android")]
mod auto_jni;

use std::sync::Arc;

use aria_app_core::AppCore;
use tauri::{Emitter, Manager};

pub struct AppState {
    pub core: Arc<AppCore>,
}

static GLOBAL_APP_CORE: std::sync::OnceLock<Arc<AppCore>> = std::sync::OnceLock::new();
static APP_CORE_INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static MAIN_RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

pub fn try_get_or_init_app_core() -> Result<Arc<AppCore>, String> {
    if let Some(core) = GLOBAL_APP_CORE.get() {
        return Ok(core.clone());
    }
    let _init_guard = APP_CORE_INIT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(core) = GLOBAL_APP_CORE.get() {
        return Ok(core.clone());
    }
    let rt = get_main_runtime();
    let _guard = rt.enter();
    let core = Arc::new(AppCore::new().map_err(|err| err.to_string())?);
    let _ = GLOBAL_APP_CORE.set(core.clone());
    Ok(core)
}

pub fn get_or_init_app_core() -> Arc<AppCore> {
    try_get_or_init_app_core().expect("failed to initialize Aria core")
}

pub fn get_app_core() -> Option<Arc<AppCore>> {
    try_get_or_init_app_core().ok()
}

pub fn get_main_runtime() -> &'static tokio::runtime::Runtime {
    MAIN_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .thread_stack_size(4 * 1024 * 1024)
            .enable_all()
            .build()
            .expect("failed to initialize main tokio runtime")
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let core = get_or_init_app_core();
    let setup_core = core.clone();
    let run_core = core.clone();

    tauri::Builder::default()
        .manage(AppState { core })
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let asset_scope = app.asset_protocol_scope();
            for dir in setup_core.artwork_cache_dirs() {
                let _ = std::fs::create_dir_all(&dir);
                let _ = asset_scope.allow_directory(&dir, true);
            }
            for root in setup_core.library_roots_now() {
                let _ = asset_scope.allow_directory(&root.path, true);
            }
            let mut events = setup_core.subscribe();
            let forwarder_core = setup_core.clone();

            tauri::async_runtime::spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(event) => {
                            let _ = app_handle.emit("aria://app-event", event);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                            eprintln!("[tauri] app-event forwarder lagged by {missed} events; resyncing playback snapshot");
                            let snapshot = forwarder_core.playback_snapshot().await;
                            let _ = app_handle.emit(
                                "aria://app-event",
                                aria_domain::AppEvent::Playback(
                                    aria_domain::PlaybackEvent::SnapshotChanged(snapshot),
                                ),
                            );
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
            });

            #[cfg(not(target_os = "android"))]
            {
                let vis_app_handle = app.handle().clone();
                let mut vis_events = setup_core.subscribe_visualizer();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match vis_events.recv().await {
                            Ok(frame) => {
                                let _ = vis_app_handle.emit("aria://visualizer-frame", frame);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::system::bootstrap,
            commands::system::pick_directory,
            commands::system::open_directory,
            commands::system::open_url,
            commands::system::show_in_explorer,
            commands::system::debug_log,
            commands::context::fetch_context_notes,
            commands::context::cancel_context_notes,
            commands::context::update_ai_notes_settings,
            commands::context::list_ai_models,
            commands::context::test_ai_connection,
            commands::context::get_ai_cache_stats,
            commands::context::clear_ai_cache,
            commands::context::run_ai_library_task,
            commands::library::inspect_library_root_index,
            commands::library::add_library_root,
            commands::library::update_library_root,
            commands::library::remove_library_root,
            commands::library::clear_library,
            commands::library::start_library_scan,
            commands::library::refresh_library_root,
            commands::library::import_library_folder,
            commands::library::export_library_root_index,
            commands::library::set_field_mappings,
            commands::library::set_catalog_rules,
            commands::library::read_track_raw_tags,
            commands::library::export_field_to_tag,
            commands::library::edit_track_tags,
            commands::library::rescan_tracks,
            commands::playback::get_playback_snapshot,
            commands::playback::get_tonality_snapshot,
            commands::playback::get_track_waveform,
            commands::playback::set_visualizer_active,
            commands::playback::set_tonality_home_key,
            commands::playback::set_tonality_baroque_pitch,
            commands::playback::set_tonality_expanded,
            commands::playback::play,
            commands::playback::play_track,
            commands::playback::add_to_queue,
            commands::playback::replace_queue,
            commands::playback::previous_track,
            commands::playback::next_track,
            commands::playback::play_queue_index,
            commands::playback::shuffle_queue,
            commands::playback::restore_queue_order,
            commands::playback::pause,
            commands::playback::stop,
            commands::playback::seek,
            commands::playlists::create_playlist,
            commands::playlists::add_tracks_to_playlist,
            commands::playlists::rename_playlist,
            commands::playlists::delete_playlist,
            commands::playlists::regenerate_playlist_icon,
            commands::playlists::export_playlist_m3u,
            commands::playlists::pick_playlist_file,
            commands::playlists::get_playlist_import_preview,
            commands::playlists::commit_playlist_import,
            commands::playlists::remove_tracks_from_playlist,
            commands::playlists::reorder_playlist_tracks,
            commands::playlists::reorder_playlists,
            commands::settings::update_theme,
            commands::settings::update_track_table_settings,
            commands::settings::update_album_track_table_settings,
            commands::settings::update_playlist_track_table_settings,
            commands::settings::list_output_devices,
            commands::settings::refresh_output_devices,
            commands::settings::update_playback_preferences,
            commands::settings::update_auto_sync_on_startup,
            commands::settings::update_remote_storage_only,
            commands::settings::update_android_auto_title_scroll,
            commands::settings::update_logging_settings,
            commands::settings::update_tonality_analysis_mode,
            commands::settings::get_diagnostic_logs,
            commands::settings::clear_diagnostic_logs,
            commands::settings::export_diagnostic_logs_text,
            commands::settings::get_diagnostic_log_path,
            commands::settings::get_default_catalog_export_dir,
            commands::settings::update_catalog_export_settings,
            commands::settings::export_catalog_now,
            commands::remote::get_remote_targets,
            commands::remote::save_remote_target,
            commands::remote::delete_remote_target,
            commands::remote::clear_remote_target,
            commands::remote::test_remote_target,
            commands::remote::start_gdrive_auth_flow,
            commands::remote::complete_gdrive_auth_flow,
            commands::remote::upload_album_to_target,
            commands::remote::upload_playlist_to_target,
            commands::remote::delete_album_from_target,
            commands::remote::delete_playlist_from_target,
            commands::remote::get_remote_synced_items,
            commands::remote::get_remote_cache_status,
            commands::remote::clear_remote_cache,
            commands::remote::sync_remote_target,
            commands::remote::sync_all_remote_targets
        ])
        .build(tauri::generate_context!())
        .expect("error while building aria")
        .run(move |_app_handle, event| match event {
            tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::CloseRequested { .. },
                ..
            }
            | tauri::RunEvent::ExitRequested { .. }
            | tauri::RunEvent::Exit => {
                run_core.shutdown();
            }
            _ => {}
        });
}

#[cfg(target_os = "android")]
fn read_android_context_dir(
    env: &mut jni::JNIEnv,
    context: &jni::objects::JObject,
    method: &str,
) -> Option<std::path::PathBuf> {
    if context.is_null() {
        return None;
    }
    let file_obj = match env
        .call_method(context, method, "()Ljava/io/File;", &[])
        .and_then(|v| v.l())
    {
        Ok(obj) if !obj.is_null() => obj,
        _ => {
            let _ = env.exception_clear();
            return None;
        }
    };
    let path_obj = match env
        .call_method(&file_obj, "getAbsolutePath", "()Ljava/lang/String;", &[])
        .and_then(|v| v.l())
    {
        Ok(obj) if !obj.is_null() => obj,
        _ => {
            let _ = env.exception_clear();
            return None;
        }
    };
    let jstr = jni::objects::JString::from(path_obj);
    let result = match env.get_string(&jstr) {
        Ok(s) => Some(std::path::PathBuf::from(String::from(s))),
        Err(_) => {
            let _ = env.exception_clear();
            None
        }
    };
    result
}

#[cfg(target_os = "android")]
pub(crate) fn register_android_storage_dirs(
    env: &mut jni::JNIEnv,
    context: &jni::objects::JObject,
) {
    let files_dir = read_android_context_dir(env, context, "getFilesDir");
    let cache_dir = read_android_context_dir(env, context, "getCacheDir");
    aria_domain::set_android_app_dirs(files_dir, cache_dir);
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeRegisterContext(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    context: jni::objects::JObject,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        register_android_storage_dirs(&mut env, &context);
        aria_app_core::register_android_context(&mut env, &context);
        android_secret_cipher::register_android_secret_cipher(&mut env, &context);
    }));
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_aria_player_AriaPlaybackService_nativeLogDiagnostic(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    level_int: jni::sys::jint,
    subsystem_str: jni::objects::JString,
    message_str: jni::objects::JString,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let subsystem: String = match env.get_string(&subsystem_str) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                "General".into()
            }
        };
        let message: String = match env.get_string(&message_str) {
            Ok(s) => s.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        let level = match level_int {
            0 => aria_domain::DiagnosticLogLevel::Trace,
            1 => aria_domain::DiagnosticLogLevel::Debug,
            2 => aria_domain::DiagnosticLogLevel::Info,
            3 => aria_domain::DiagnosticLogLevel::Warn,
            4 => aria_domain::DiagnosticLogLevel::Error,
            _ => aria_domain::DiagnosticLogLevel::Info,
        };
        let sub = aria_domain::DiagnosticSubsystem::from_str_loose(&subsystem);
        aria_domain::log_diagnostic(sub, level, message, None);
    }));
}
