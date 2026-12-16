//! Application state shared by commands, hotkeys and the tray.

use parachute_core::agent::Agent;
use parachute_core::auth::{AccountSummary, AuthManager};
use parachute_core::config::{data_dir, Settings};
use parachute_core::openai::{ModelClient, ModelInfo};
use parachute_core::platform::Platform;
use parachute_core::types::{AgentEvent, VoiceEvent};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

/// Snapshot sent to the UI.
#[derive(Serialize, Clone)]
pub struct UiState {
    pub account: Option<AccountSummary>,
    pub has_api_key: bool,
    /// Signed in with plan usage, or an API key is configured and selected.
    pub ready: bool,
    pub models: Vec<ModelInfo>,
    pub model: String,
    pub settings: Settings,
    pub running: bool,
    pub listening: bool,
    pub signing_in: bool,
    /// One quiet line (startup or configuration problem), if any.
    pub notice: Option<String>,
    /// Side of the window the rail is on ("left" | "right"); the panel opens on the other.
    pub dock: &'static str,
}

pub struct Core {
    pub app: AppHandle,
    pub settings: RwLock<Settings>,
    pub platform: Platform,
    pub auth: Arc<AuthManager>,
    pub client: RwLock<Arc<ModelClient>>,
    pub agent: Arc<Agent>,
    pub models: RwLock<Vec<ModelInfo>>,
    pub signing_in: AtomicBool,
    /// Push-to-talk key currently held.
    pub ptt_held: AtomicBool,
    pub live: Mutex<Option<(String, tokio::sync::mpsc::Sender<Vec<u8>>)>>,
    pub layout: Mutex<String>,
    notice: Mutex<Option<String>>,
}

impl Core {
    pub fn init(app: AppHandle) -> anyhow::Result<Arc<Self>> {
        let mut settings = Settings::load();
        let mut notice = None;
        let platform = match parachute_win::platform(&settings) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("platform init failed: {e:#}");
                notice = Some(format!("Screen control unavailable: {e}"));
                parachute_core::platform::null::platform()
            }
        };
        // Match DxgiScreen's startup fallback after a display is disconnected.
        if settings.monitor >= platform.screen.monitors().len() {
            settings.monitor = 0;
        }
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        let auth = AuthManager::new(dir, platform.secrets.clone())?;
        let client = ModelClient::new(auth.clone(), settings.use_api_key);
        let agent = Agent::new(platform.clone(), client.clone(), settings.clone());

        let core = Arc::new(Self {
            app,
            settings: RwLock::new(settings),
            platform,
            auth,
            client: RwLock::new(client),
            agent,
            models: RwLock::new(Vec::new()),
            signing_in: AtomicBool::new(false),
            ptt_held: AtomicBool::new(false),
            live: Mutex::new(None),
            layout: Mutex::new("rail".into()),
            notice: Mutex::new(notice),
        });
        core.install_voice_sink();
        Ok(core)
    }

    /// Work that needs the app fully set up: model list and always-listening.
    pub fn after_start(self: &Arc<Self>) {
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            if core.is_ready() {
                if let Err(e) = core.refresh_models().await {
                    tracing::warn!("model list: {e:#}");
                }
                if core.settings.read().always_listening {
                    let _ = core.platform.voice.start_listening();
                }
            }
            core.emit_state();
        });
    }

    pub fn set_notice(&self, text: String) {
        *self.notice.lock() = Some(text);
    }

    pub fn is_ready(&self) -> bool {
        let s = self.settings.read();
        if s.use_api_key {
            return self.auth.api_key().is_some();
        }
        self.auth.active_account().is_some_and(|a| a.plan_usage)
    }

    pub fn ui_state(&self) -> UiState {
        let settings = self.settings.read().clone();
        UiState {
            account: self.auth.active_account(),
            has_api_key: self.auth.api_key().is_some(),
            ready: self.is_ready(),
            models: self.models.read().clone(),
            model: settings.model.clone(),
            running: self.agent.is_running(),
            listening: self.platform.voice.is_listening(),
            signing_in: self.signing_in.load(Ordering::SeqCst),
            notice: self.notice.lock().clone(),
            dock: self
                .app
                .try_state::<crate::window::Placement>()
                .map(|p| p.dock().as_str())
                .unwrap_or("right"),
            settings,
        }
    }

    pub fn emit_state(&self) {
        let _ = self.app.emit("state", self.ui_state());
    }

    /// Rebuild the model client after auth changes (sign-in, sign-out, API-key toggle).
    pub fn rebuild_client(&self) {
        let use_key = self.settings.read().use_api_key;
        let client = ModelClient::new(self.auth.clone(), use_key);
        self.agent.set_client(client.clone());
        *self.client.write() = client;
    }

    /// Fetch the account's model list; pick the default (Terra) if none chosen or the choice vanished.
    pub async fn refresh_models(&self) -> anyhow::Result<Vec<ModelInfo>> {
        let client = self.client.read().clone();
        let models = client.list_models().await?;
        *self.models.write() = models.clone();
        let current = self.settings.read().model.clone();
        let valid = !current.is_empty() && models.iter().any(|m| m.slug == current);
        if !valid {
            if let Some(slug) = ModelClient::pick_default_model(&models) {
                self.update_settings(|s| s.model = slug);
            }
        }
        Ok(models)
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) {
        let snapshot = {
            let mut s = self.settings.write();
            f(&mut s);
            s.clone()
        };
        if let Err(e) = snapshot.save() {
            tracing::warn!("save settings: {e:#}");
        }
        self.agent.update_settings(snapshot);
    }

    /// Run a task, or steer the running one.
    pub fn submit(self: &Arc<Self>, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.agent.is_running() {
            self.agent.steer(text);
            return;
        }
        let core = self.clone();
        tauri::async_runtime::spawn(async move { core.run(text, None).await });
    }

    pub async fn run(self: Arc<Self>, task: String, audio: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
        let app = self.app.clone();
        let forward = tauri::async_runtime::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let _ = app.emit("agent", &ev);
            }
        });

        if audio.is_none() && self.settings.read().model.is_empty() {
            if let Err(e) = self.refresh_models().await {
                let _ = tx.send(AgentEvent::Error { message: format!("Couldn't load models: {e}") });
            }
        }
        let result = match audio {
            Some(audio) => self.agent.run_live(tx.clone(), audio).await,
            None => self.agent.run(task, tx.clone()).await,
        };
        if let Err(e) = result {
            let _ = tx.send(AgentEvent::Error { message: e.to_string() });
            let _ = tx.send(AgentEvent::RunFinished { summary: String::new(), steps: 0, ok: false });
        }
        drop(tx);
        let _ = forward.await;
        self.emit_state();
    }

    /// Emergency stop: cancel the agent and silence voice.
    pub fn stop(&self) {
        self.agent.cancel();
        self.platform.voice.stop_speaking();
        if !self.settings.read().always_listening {
            self.platform.voice.stop_listening();
        }
        self.platform.overlay.clear(None);
    }

    fn install_voice_sink(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.platform.voice.set_sink(Arc::new(move |ev: VoiceEvent| {
            let Some(core) = weak.upgrade() else { return };
            let _ = core.app.emit("voice", &ev);
            if core.live.lock().is_some() { return; }
            if matches!(ev, VoiceEvent::Listening(true)) && core.is_ready() {
                let agent = core.agent.clone();
                tauri::async_runtime::spawn(async move { agent.warm_voice().await });
            }
            if let VoiceEvent::Final(text) = ev {
                core.submit(text);
            }
        }));
    }
}
