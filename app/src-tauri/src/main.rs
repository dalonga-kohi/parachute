// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod memory;
mod hotkeys;
mod state;
mod window;

use std::sync::Arc;
use tauri::Manager;

fn main() {
    #[cfg(windows)]
    if !window::acquire_single_instance() {
        return;
    }
    parachute_win::init_process();
    init_logging();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(hotkeys::on_shortcut)
                .build(),
        )
        .setup(|app| {
            let core = state::Core::init(app.handle().clone())?;
            app.manage(core.clone());
            window::setup(app)?;
            window::setup_tray(app)?;
            if let Err(e) = hotkeys::register(app.handle(), &core.settings.read()) {
                tracing::warn!("hotkeys: {e}");
                core.set_notice(format!("Shortcut error: {e}"));
            }
            core.after_start();
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Moved(pos) = event {
                if window.label() == "main" {
                    window::on_moved(window.app_handle(), *pos);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            memory::get_memory,
            memory::save_memory,
            commands::get_state,
            commands::discover_mcp,
            commands::shortcut,
            commands::sign_in,
            commands::cancel_sign_in,
            commands::sign_out,
            commands::list_models,
            commands::set_model,
            commands::live_task,
            commands::live_audio,
            commands::run_task,
            commands::steer,
            commands::stop,
            commands::reset,
            commands::list_monitors,
            commands::save_settings,
            commands::set_api_key,
            commands::voice_start,
            commands::voice_stop,
            commands::set_layout,
            commands::hide_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Parachute");
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let dir = parachute_core::config::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,tao=warn,wry=warn"));
    match std::fs::File::create(dir.join("parachute.log")) {
        Ok(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(Arc::new(file))
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        }
    }
}
