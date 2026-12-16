//! Tauri commands invoked by the UI.

use crate::state::{Core, UiState};
use crate::{hotkeys, window};
use parachute_core::config::Settings;
use parachute_core::openai::ModelInfo;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

type Res<T> = Result<T, String>;
type Core_<'a> = State<'a, Arc<Core>>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
pub async fn get_state(core: Core_<'_>) -> Res<UiState> {
    Ok(core.ui_state())
}

#[tauri::command]
pub async fn sign_in(app: AppHandle, core: Core_<'_>) -> Res<UiState> {
    let core = core.inner().clone();
    if core.signing_in.swap(true, Ordering::SeqCst) {
        return Err("Sign-in already in progress".into());
    }
    core.emit_state();
    // Re-authorize a saved registration (e.g. to enable plan usage after a decline).
    let reauth = core.auth.active_account().map(|a| a.client_id);
    let opener = app.clone();
    let open = Arc::new(move |url: &str| {
        if let Err(e) = opener.opener().open_url(url, None::<&str>) {
            tracing::error!("open browser: {e}");
        }
    });
    let result = core.auth.sign_in(reauth, open).await;
    core.signing_in.store(false, Ordering::SeqCst);
    window::focus_main(&app);
    match result {
        Ok(account) => {
            if core.settings.read().use_api_key {
                core.update_settings(|s| s.use_api_key = false);
            }
            core.rebuild_client();
            if account.plan_usage {
                if let Err(e) = core.refresh_models().await {
                    tracing::warn!("model list: {e:#}");
                }
            }
            core.emit_state();
            if !account.plan_usage {
                return Err("ChatGPT plan usage wasn't allowed. Enable it in Settings.".into());
            }
            Ok(core.ui_state())
        }
        Err(e) => {
            core.emit_state();
            Err(err(e))
        }
    }
}

#[tauri::command]
pub async fn cancel_sign_in(core: Core_<'_>) -> Res<()> {
    core.auth.cancel_sign_in();
    core.signing_in.store(false, Ordering::SeqCst);
    core.emit_state();
    Ok(())
}

#[tauri::command]
pub async fn sign_out(core: Core_<'_>) -> Res<UiState> {
    core.stop();
    let r = core.auth.sign_out().await;
    core.models.write().clear();
    core.rebuild_client();
    core.emit_state();
    r.map_err(err)?;
    Ok(core.ui_state())
}

#[tauri::command]
pub async fn list_models(core: Core_<'_>) -> Res<Vec<ModelInfo>> {
    let r = core.refresh_models().await.map_err(err);
    core.emit_state();
    r
}

#[tauri::command]
pub async fn set_model(core: Core_<'_>, model: String) -> Res<()> {
    core.update_settings(|s| s.model = model);
    Ok(())
}

#[tauri::command]
pub async fn live_task(core: Core_<'_>, id: String) -> Res<()> {
    if !core.is_ready() || !core.settings.read().use_api_key {
        return Err("Select API key mode to use Live voice".into());
    }
    let (tx, rx) = tokio::sync::mpsc::channel(20);
    {
        let mut live = core.live.lock();
        if live.is_some() || core.agent.is_running() || core.platform.voice.is_listening() {
            return Err("Stop the current task and local listening first".into());
        }
        *live = Some((id, tx));
    }
    core.inner().clone().run(String::new(), Some(rx)).await;
    core.live.lock().take();
    Ok(())
}

/// Takes the PCM packet as a raw IPC body, with the session id in a header.
#[tauri::command]
pub fn live_audio(core: Core_<'_>, request: tauri::ipc::Request<'_>) -> Res<()> {
    let tauri::ipc::InvokeBody::Raw(pcm) = request.body() else {
        return Err("Expected raw PCM".into());
    };
    if pcm.len() != 2400 { return Err("Expected 50 ms of mono PCM".into()); }
    let id = request.headers().get("x-live-session").and_then(|v| v.to_str().ok()).ok_or("Missing Live session")?;
    let live = core.live.lock();
    let (_, tx) = live.as_ref().filter(|(session, _)| session == id)
        .ok_or("Live session ended")?;
    tx.try_send(pcm.clone()).map_err(|_| "Live audio stalled or stopped".into())
}

#[tauri::command]
pub async fn run_task(core: Core_<'_>, text: String) -> Res<()> {
    // Simple commands run locally and need no account.
    if core.inner().try_quick(&text) {
        return Ok(());
    }
    if !core.is_ready() {
        return Err("Sign in first".into());
    }
    if core.agent.is_running() {
        return Err("Already working — your message was not sent".into());
    }
    core.inner().submit(text);
    Ok(())
}

#[tauri::command]
pub async fn steer(core: Core_<'_>, text: String) -> Res<()> {
    if !core.is_ready() {
        return Err("Sign in first".into());
    }
    core.inner().submit(text);
    Ok(())
}

#[tauri::command]
pub async fn stop(core: Core_<'_>) -> Res<()> {
    core.stop();
    Ok(())
}

#[tauri::command]
pub async fn reset(core: Core_<'_>) -> Res<()> {
    core.stop();
    core.agent.reset_conversation();
    Ok(())
}

#[tauri::command]
pub async fn list_monitors(core: Core_<'_>) -> Res<Vec<parachute_core::types::MonitorInfo>> {
    Ok(core.platform.screen.monitors())
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, core: Core_<'_>, settings: Settings) -> Res<UiState> {
    let old = core.settings.read().clone();
    if settings.use_api_key && core.auth.api_key().is_none() {
        return Err("Add an API key first".into());
    }
    if old.monitor != settings.monitor {
        if core.agent.is_running() || core.live.lock().is_some() {
            return Err("Stop the current task before switching screens".into());
        }
        core.platform.screen.set_monitor(settings.monitor).map_err(err)?;
    }
    core.update_settings(|s| *s = settings.clone());

    if old.cursor_mode != settings.cursor_mode {
        core.platform.input.set_cursor_mode(settings.cursor_mode);
    }
    if old.pointer_tolerance != settings.pointer_tolerance {
        core.platform.input.set_pointer_tolerance(&settings.pointer_tolerance);
    }
    if old.use_api_key != settings.use_api_key {
        core.models.write().clear();
        core.rebuild_client();
        if core.is_ready() {
            // The model list is a network call; answer the toggle now and update when it lands.
            let core = core.inner().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = core.refresh_models().await {
                    tracing::warn!("model list: {e:#}");
                }
                core.emit_state();
            });
        }
    }
    if old.always_listening != settings.always_listening {
        if settings.always_listening && core.is_ready() {
            core.platform.voice.start_listening().map_err(err)?;
        } else if !settings.always_listening {
            core.platform.voice.stop_listening();
        }
    }
    let hotkeys_changed = old.hotkey_toggle_window != settings.hotkey_toggle_window
        || old.hotkey_push_to_talk != settings.hotkey_push_to_talk
        || old.hotkey_stop != settings.hotkey_stop;
    if hotkeys_changed {
        if let Err(e) = hotkeys::register(&app, &settings) {
            // Roll back to the shortcuts that worked.
            core.update_settings(|s| {
                s.hotkey_toggle_window = old.hotkey_toggle_window.clone();
                s.hotkey_push_to_talk = old.hotkey_push_to_talk.clone();
                s.hotkey_stop = old.hotkey_stop.clone();
            });
            let _ = hotkeys::register(&app, &core.settings.read());
            core.emit_state();
            return Err(format!("Shortcut not available: {e}"));
        }
    }
    core.emit_state();
    Ok(core.ui_state())
}

#[tauri::command]
pub async fn set_api_key(core: Core_<'_>, key: Option<String>) -> Res<UiState> {
    let key = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    core.auth.set_api_key(key.as_deref()).map_err(err)?;
    if key.is_none() && core.settings.read().use_api_key {
        core.update_settings(|s| s.use_api_key = false);
    }
    core.rebuild_client();
    core.emit_state();
    Ok(core.ui_state())
}

#[tauri::command]
pub async fn voice_start(core: Core_<'_>) -> Res<()> {
    if !core.is_ready() {
        return Err("Sign in first".into());
    }
    core.platform.voice.start_listening().map_err(err)
}

#[tauri::command]
pub async fn voice_stop(core: Core_<'_>) -> Res<()> {
    core.platform.voice.finish_listening();
    Ok(())
}

#[tauri::command]
pub async fn set_layout(app: AppHandle, core: Core_<'_>, layout: String) -> Res<()> {
    window::apply_layout(&app, &layout).map_err(err)?;
    if layout == "panel" { core.prewarm(); }
    *core.layout.lock() = layout;
    Ok(())
}

#[tauri::command]
pub async fn hide_window(app: AppHandle) -> Res<()> {
    window::hide_main(&app);
    Ok(())
}

#[tauri::command]
pub async fn discover_mcp(executable: String, args: Vec<String>) -> Res<Vec<String>> {
    let settings = Settings { mcp_executable: executable, mcp_args: args, ..Default::default() };
    let result = parachute_core::mcp::exchange(&settings, "", "{}").await.map_err(err)?;
    let tools = result["tools"].as_array().ok_or("Missing MCP tool list")?;
    Ok(tools.iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect())
}

#[tauri::command]
pub async fn shortcut(core: Core_<'_>, target: String, query: String) -> Res<()> {
    if core.agent.is_running() { return Err("Finish the current task first".into()); }
    let action = parachute_core::agent::shortcut(&target, Some(&query)).map_err(err)?;
    let input = core.platform.input.clone();
    let result = tokio::task::spawn_blocking(move || input.execute(&action)).await.map_err(err)?.map_err(err)?;
    if result.ok { Ok(()) } else { Err(result.note) }
}
