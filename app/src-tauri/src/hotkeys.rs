//! Global shortcuts: show/hide, push-to-talk (hold), emergency stop.

use crate::state::Core;
use crate::window;
use parachute_core::config::Settings;
use parking_lot::Mutex;
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

#[derive(Default)]
struct Bound {
    toggle: Option<Shortcut>,
    talk: Option<Shortcut>,
    stop: Option<Shortcut>,
}

static BOUND: Mutex<Bound> = Mutex::new(Bound { toggle: None, talk: None, stop: None });

fn parse(s: &str) -> anyhow::Result<Option<Shortcut>> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    Shortcut::from_str(s).map(Some).map_err(|e| anyhow::anyhow!("\"{s}\": {e}"))
}

/// (Re)register all shortcuts from settings.
pub fn register(app: &AppHandle, s: &Settings) -> anyhow::Result<()> {
    let next = Bound {
        toggle: parse(&s.hotkey_toggle_window)?,
        talk: parse(&s.hotkey_push_to_talk)?,
        stop: parse(&s.hotkey_stop)?,
    };
    let gs = app.global_shortcut();
    gs.unregister_all()?;
    for sc in [&next.toggle, &next.talk, &next.stop].into_iter().flatten() {
        gs.register(*sc).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    *BOUND.lock() = next;
    Ok(())
}

pub fn on_shortcut(app: &AppHandle, shortcut: &Shortcut, event: ShortcutEvent) {
    let Some(core) = app.try_state::<Arc<Core>>().map(|s| s.inner().clone()) else { return };
    let pressed = event.state() == ShortcutState::Pressed;
    let (is_toggle, is_talk, is_stop) = {
        let b = BOUND.lock();
        (
            b.toggle.as_ref() == Some(shortcut),
            b.talk.as_ref() == Some(shortcut),
            b.stop.as_ref() == Some(shortcut),
        )
    };

    if is_stop && pressed {
        core.stop();
    } else if is_toggle && pressed {
        window::toggle(app, &core);
    } else if is_talk {
        if !core.is_ready() || core.live.lock().is_some() {
            return;
        }
        if pressed {
            if !core.ptt_held.swap(true, Ordering::SeqCst) {
                core.platform.voice.stop_speaking();
                if let Err(e) = core.platform.voice.start_listening() {
                    tracing::warn!("voice: {e:#}");
                }
            }
        } else if core.ptt_held.swap(false, Ordering::SeqCst) && !core.settings.read().always_listening {
            // The final transcript arrives through the voice sink and is submitted there.
            core.platform.voice.finish_listening();
        }
    }
}
