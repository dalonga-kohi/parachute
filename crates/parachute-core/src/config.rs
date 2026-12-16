//! Persisted settings (`%APPDATA%\Parachute\settings.json`).

use crate::types::CursorMode;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Model slug. Empty = pick automatically (newest "terra" model in the account's list).
    pub model: String,
    /// Reasoning effort passed as `reasoning.effort` ("none"/"minimal"/"low"/"medium"/"high"); empty = model default.
    pub reasoning_effort: String,
    /// Optional `service_tier` (e.g. "priority", "ultrafast" where the account/model supports it); empty = default.
    pub service_tier: String,
    /// Longest edge (px) of screenshots sent to the model. Smaller = faster.
    pub max_image_edge: u32,
    /// JPEG quality 1..=100.
    pub jpeg_quality: u8,
    /// Image `detail` field: "original" | "high" | "auto" | "low".
    pub image_detail: String,
    /// Send the UI-Automation element list with each observation.
    pub include_ui_tree: bool,
    /// Screen must be still this long before observing (ms).
    pub settle_quiet_ms: u32,
    /// Upper bound on settle wait (ms).
    pub settle_max_ms: u32,
    /// Max model steps per task.
    pub max_steps: u32,
    /// Monitor index to capture/control.
    pub monitor: usize,
    pub cursor_mode: CursorMode,
    /// Speak the agent's narration aloud.
    pub voice_replies: bool,
    /// Keep listening for voice commands continuously (otherwise push-to-talk).
    pub always_listening: bool,
    pub wake_word: bool,
    pub continuous_live: bool,
    pub expressive_voice: bool,
    pub mcp_executable: String,
    pub mcp_args: Vec<String>,
    pub mcp_allowed: Vec<String>,
    #[serde(skip)]
    pub recall: String,
    /// Recognition language tag, e.g. "en-US", "pl-PL". Empty = automatic detection.
    pub speech_language: String,
    /// Global shortcuts (Tauri accelerator syntax).
    pub hotkey_toggle_window: String,
    pub hotkey_push_to_talk: String,
    pub hotkey_stop: String,
    /// Use an OpenAI API key instead of ChatGPT sign-in (stored DPAPI-protected, not in this file).
    pub use_api_key: bool,
    /// Use the Responses WebSocket transport (falls back to HTTP automatically).
    pub prefer_websocket: bool,
    /// Pause a few seconds before sending messages or permanently deleting, so the user can
    /// press Esc to cancel.
    pub review_sensitive: bool,
    /// Yield to the user: physical mouse or keyboard input pauses the agent's actions.
    pub user_takeover: bool,
    /// How far the mouse must move to count as the user taking over:
    /// "sensitive" (5 px), "standard" (10 px) or "controller" (16 px, ignores slow drift).
    pub pointer_tolerance: String,
    /// Run simple commands (scroll, open an app, media keys) locally without the model.
    pub local_commands: bool,
    /// With the panel closed, show the floating blob-and-prompt HUD instead of the side rail.
    pub minimal_hud: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            model: String::new(),
            reasoning_effort: "low".into(),
            service_tier: String::new(),
            max_image_edge: 1366,
            jpeg_quality: 80,
            image_detail: "original".into(),
            include_ui_tree: true,
            settle_quiet_ms: 140,
            settle_max_ms: 1500,
            max_steps: 150,
            monitor: 0,
            cursor_mode: CursorMode::Restore,
            voice_replies: true,
            always_listening: false,
            wake_word: true,
            continuous_live: false,
            expressive_voice: true,
            mcp_executable: String::new(),
            mcp_args: vec![],
            mcp_allowed: vec![],
            recall: String::new(),
            speech_language: String::new(),
            hotkey_toggle_window: "Ctrl+Alt+Space".into(),
            hotkey_push_to_talk: "Ctrl+Alt+V".into(),
            hotkey_stop: "Ctrl+Alt+Q".into(),
            use_api_key: false,
            prefer_websocket: true,
            review_sensitive: true,
            user_takeover: true,
            pointer_tolerance: "standard".into(),
            local_commands: true,
            minimal_hud: true,
        }
    }
}

/// `%APPDATA%\Parachute` on Windows, `~/.config/parachute` elsewhere.
pub fn data_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    if cfg!(windows) { base.join("Parachute") } else { base.join("parachute") }
}

impl Settings {
    pub fn path() -> PathBuf {
        data_dir().join("settings.json")
    }
    pub fn load() -> Self {
        std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> crate::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}
