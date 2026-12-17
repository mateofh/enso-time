mod actions;
mod activitywatch;
mod blueprint;
#[cfg(test)]
mod calibration;
mod capture_gaps;
mod capture_health;
mod case_refs;
mod commands;
mod connectors;
mod diagnostics;
mod episodes;
mod features;
mod installer_smoke;
mod intelligence;
#[cfg(all(target_os = "macos", not(test)))]
mod macos_capture;
mod models;
mod native_copy;
mod ocel;
mod process_context;
mod readiness;
mod runtime_sessions;
mod screen_ocr;
mod screenshots;
mod storage;
mod work_alignment;

use activitywatch::ActivityWatchRuntime;
use commands::AppState;
use std::sync::Arc;
use storage::{prepare_projection_v2, LocalStore};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, RunEvent};
#[cfg(target_os = "macos")]
use tauri_plugin_autostart::MacosLauncher;

pub fn run() {
    let smoke =
        installer_smoke::InstallerSmoke::from_args().expect("invalid installer smoke arguments");
    let smoke_root = smoke.as_ref().map(|context| context.root.clone());
    let mut builder = tauri::Builder::default();
    // An isolated smoke launch must not wake an already running personal instance.
    if smoke.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_main_window(app);
        }));
    }
    let app = builder
        .plugin({
            let autostart = tauri_plugin_autostart::Builder::new();
            #[cfg(target_os = "macos")]
            let autostart = autostart.macos_launcher(MacosLauncher::LaunchAgent);
            autostart.build()
        })
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            let app_data_dir = if let Some(context) = smoke {
                let root = context.root.clone();
                app.manage(context);
                root
            } else {
                app.path().app_data_dir().map_err(|error| {
                    format!("No se pudo resolver el directorio de datos: {error}")
                })?
            };
            std::fs::create_dir_all(&app_data_dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&app_data_dir, std::fs::Permissions::from_mode(0o700))?;
            }
            prepare_projection_v2(&app_data_dir)?;
            let store = Arc::new(LocalStore::open(&app_data_dir.join("enso-time.sqlite"))?);
            let packaged_resources = app.path().resource_dir().map_err(|error| {
                format!("No se pudo resolver el directorio de recursos: {error}")
            })?;
            let development_resources =
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources");
            let resource_dir = resolve_resource_dir(packaged_resources, development_resources);
            let capture_gate = Arc::new(commands::CaptureGate::new());
            let connector_gateway = Arc::new(connectors::ConnectorGateway::new(
                Arc::clone(&store),
                Arc::clone(&capture_gate),
            ));
            let activity = Arc::new(ActivityWatchRuntime::start_with_gateway(
                &app_data_dir.join("activitywatch"),
                resource_dir,
                Arc::clone(&connector_gateway),
            )?);
            let settings = store.settings()?;
            activity.set_excluded_apps(&settings.deep_capture.excluded_apps);
            if settings.onboarding_completed && settings.autostart {
                use tauri_plugin_autostart::ManagerExt;
                if let Err(error) = app.autolaunch().enable() {
                    eprintln!("Ensō Time autostart: {error}");
                }
            }
            // The server starts in a dedicated thread; watchers retry briefly while
            // Rocket binds its loopback socket. The worker deliberately reads capture
            // settings only after acquiring the gate so deletion cannot leave it with
            // a stale onboarding snapshot.
            let watcher_activity = Arc::clone(&activity);
            let watcher_gate = Arc::clone(&capture_gate);
            let watcher_store = Arc::clone(&store);
            std::thread::Builder::new()
                .name("enso-watcher-bootstrap".into())
                .spawn(move || {
                    for _ in 0..20 {
                        if watcher_activity.port_if_ready().is_some() {
                            if let Err(error) = commands::bootstrap_watchers_if_current(
                                &watcher_store,
                                &watcher_activity,
                                &watcher_gate,
                            ) {
                                eprintln!("Ensō Time watchers: {error}");
                            }
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    }
                    eprintln!("Ensō Time: el servicio local no respondió a tiempo");
                })?;
            let scheduler = commands::start_scheduler(
                app.handle().clone(),
                Arc::clone(&store),
                Arc::clone(&activity),
                Arc::clone(&capture_gate),
                app_data_dir.clone(),
            )?;
            let state = AppState {
                store,
                activity,
                app_data_dir,
                scheduler,
                capture_gate,
                connector_gateway,
            };
            app.manage(state);
            install_tray(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            installer_smoke::complete_installer_smoke_test,
            commands::get_settings,
            commands::save_settings,
            commands::get_tracking_status,
            commands::retry_capture,
            commands::request_accessibility_permission,
            commands::get_timeline,
            commands::get_work_alignment,
            commands::list_classification_rules,
            commands::list_review_groups,
            commands::apply_review_group,
            commands::list_unlabeled_episodes,
            commands::label_episode,
            commands::capture_gap_notice,
            commands::dismiss_capture_gap_notice,
            commands::undo_review_operation,
            commands::save_session_classification,
            commands::clear_session_classification,
            commands::preview_classification_rule,
            commands::save_classification_rule,
            commands::delete_classification_rule,
            commands::list_checkins,
            commands::answer_checkin,
            commands::get_study_progress,
            commands::generate_diagnostic,
            commands::save_openrouter_api_key,
            commands::delete_openrouter_api_key,
            commands::list_openrouter_models,
            commands::get_ai_configuration_status,
            commands::preview_ai_evaluation,
            commands::grant_cloud_consent,
            commands::revoke_cloud_consent,
            commands::run_ai_evaluation,
            commands::list_ai_reports,
            commands::save_ai_feedback,
            commands::save_context_observation,
            commands::get_screen_ocr_status,
            commands::request_screen_ocr_permission,
            commands::get_block_actions,
            commands::get_screenshot_status,
            commands::set_screenshot_capture_paused,
            commands::list_screenshots,
            commands::read_screenshot,
            commands::delete_screenshot,
            commands::delete_all_screenshots,
            commands::create_connector_pairing,
            commands::list_connector_clients,
            commands::revoke_connector_client,
            commands::list_workflow_intakes,
            commands::save_workflow_intake,
            commands::get_automation_blueprint_v1,
            commands::save_automation_blueprint_v1,
            commands::refresh_automation_blueprint_source_v1,
            commands::export_automation_blueprint_v1,
            commands::delete_automation_blueprint_v1,
            commands::pause_tracking,
            commands::resume_tracking,
            commands::export_data,
            commands::delete_all_data,
            commands::check_for_update,
            commands::open_external,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Ensō Time");

    app.run(|app, event| {
        if let RunEvent::ExitRequested { .. } | RunEvent::Exit = event {
            if let Some(state) = app.try_state::<AppState>() {
                if let Err(error) =
                    runtime_sessions::close_session(&state.store, chrono::Utc::now())
                {
                    eprintln!("Ensō Time uptime log: {error}");
                }
                if let Err(error) = state.activity.request_shutdown() {
                    eprintln!("Ensō Time capture cancellation: {error}");
                }
                if let Err(error) = state.scheduler.shutdown() {
                    eprintln!("Ensō Time scheduler shutdown: {error}");
                }
                if let Err(error) = state.activity.shutdown() {
                    eprintln!("Ensō Time runtime shutdown: {error}");
                }
            }
        }
    });
    if let Some(root) = smoke_root {
        if let Err(error) = std::fs::remove_dir_all(root) {
            eprintln!("Installer smoke profile cleanup failed: {error}");
            std::process::exit(1);
        }
    }
}

fn resolve_resource_dir(
    packaged: std::path::PathBuf,
    development: std::path::PathBuf,
) -> std::path::PathBuf {
    // Tauri preserves the configured `resources/` prefix in production bundles.
    // Older layouts placed its contents directly at the resource root, so accept both.
    [packaged.join("resources"), packaged, development.clone()]
        .into_iter()
        .find(|candidate| candidate.join("activitywatch").exists())
        .unwrap_or(development)
}

struct NativeMenu {
    open: MenuItem<tauri::Wry>,
    pause: MenuItem<tauri::Wry>,
    resume: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

pub(crate) fn update_tray_locale(app: &tauri::AppHandle, locale: &str) -> Result<(), String> {
    if let Some(menu) = app.try_state::<NativeMenu>() {
        let copy = native_copy::native_copy(locale);
        menu.open
            .set_text(copy.open)
            .map_err(|error| error.to_string())?;
        menu.pause
            .set_text(copy.pause)
            .map_err(|error| error.to_string())?;
        menu.resume
            .set_text(copy.resume)
            .map_err(|error| error.to_string())?;
        menu.quit
            .set_text(copy.quit)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn install_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let locale = app
        .state::<AppState>()
        .store
        .settings()
        .map_err(std::io::Error::other)?
        .locale;
    let copy = native_copy::native_copy(&locale);
    let show = MenuItem::with_id(app, "show", copy.open, true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", copy.pause, true, None::<&str>)?;
    let resume = MenuItem::with_id(app, "resume", copy.resume, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", copy.quit, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &pause, &resume, &quit])?;
    app.manage(NativeMenu {
        open: show,
        pause,
        resume,
        quit,
    });
    TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("Ensō Time")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "pause" | "resume" => {
                let worker_app = app.clone();
                let pause = event.id().as_ref() == "pause";
                tauri::async_runtime::spawn_blocking(move || {
                    let state = worker_app.state::<AppState>();
                    let generation = state.capture_gate.current_generation();
                    let result = if pause {
                        commands::pause_tracking_inner(&state, 30)
                    } else {
                        commands::resume_tracking_inner(&state)
                    };
                    if let Err(error) = result {
                        eprintln!("Ensō Time tracking action: {error}");
                        if let Err(store_error) = commands::record_native_action_error(
                            &state.store,
                            &state.capture_gate,
                            generation,
                        ) {
                            eprintln!("Ensō Time tracking error persistence: {store_error}");
                        }
                        use tauri_plugin_notification::NotificationExt;
                        let locale = state
                            .store
                            .settings()
                            .map(|settings| settings.locale)
                            .unwrap_or_else(|_| "es-419".into());
                        if let Err(notification_error) = worker_app
                            .notification()
                            .builder()
                            .title("Ensō Time")
                            .body(native_copy::native_copy(&locale).action_failed)
                            .show()
                        {
                            eprintln!(
                                "Ensō Time tracking error notification: {notification_error}"
                            );
                        }
                        show_main_window(&worker_app);
                    }
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
