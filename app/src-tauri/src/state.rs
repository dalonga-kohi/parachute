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

/// How long a partial transcript must stay the same before a simple command runs early.
const EARLY_COMMAND_PAUSE: std::time::Duration = std::time::Duration::from_millis(300);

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
    pub memory: Mutex<crate::memory::Notebook>,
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

        platform.voice.set_expressive(settings.expressive_voice);
        let memory = crate::memory::Notebook::load().unwrap_or_else(|e| {
            notice = Some(format!("Could not restore memory: {e}"));
            Default::default()
        });
        let core = Arc::new(Self {
            memory: Mutex::new(memory),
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
        let weak = Arc::downgrade(&core);
        parachute_win::on_double_escape(Arc::new(move || {
            if let Some(core) = weak.upgrade() { core.escape_stop(); }
        }));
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

    /// Connect in the background so the next task starts without a handshake.
    pub fn prewarm(&self) {
        if self.is_ready() && !self.agent.is_running() && self.live.lock().is_none() {
            let agent = self.agent.clone();
            tauri::async_runtime::spawn(async move { agent.warm().await });
        }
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
        self.platform.voice.set_expressive(snapshot.expressive_voice);
        self.agent.update_settings(snapshot);
    }

    /// Whether a simple command may run locally right now (never while the agent works:
    /// then everything the user says is guidance for it).
    fn quick_allowed(&self) -> bool {
        self.settings.read().local_commands && !self.agent.is_running() && self.live.lock().is_none()
    }

    /// Run `text` locally if it is a simple command. Returns false when it needs the agent.
    pub fn try_quick(self: &Arc<Self>, text: &str) -> bool {
        if !self.quick_allowed() {
            return false;
        }
        let at = Some(self.platform.input.user_cursor());
        let Some(quick) = parachute_core::quick::parse(text, at) else { return false };
        let core = self.clone();
        let task = text.trim().to_string();
        tauri::async_runtime::spawn(async move {
            let emit = |ev: AgentEvent| { let _ = core.app.emit("agent", &ev); };
            emit(AgentEvent::RunStarted { task });
            emit(AgentEvent::ActionStarted { summary: quick.summary.clone() });
            let started = std::time::Instant::now();
            let input = core.platform.input.clone();
            let action = quick.action.clone();
            let result = tauri::async_runtime::spawn_blocking(move || input.execute(&action)).await;
            let ok = matches!(result, Ok(Ok(ref r)) if r.ok);
            let ms = started.elapsed().as_millis() as u32;
            emit(AgentEvent::ActionFinished { summary: quick.summary.clone(), ok, ms });
            let summary = if ok { quick.summary } else { format!("Couldn't run “{}”", quick.summary) };
            emit(AgentEvent::RunFinished { summary, steps: 0, ok });
        });
        true
    }

    /// Run a task, or steer the running one.
    pub fn submit(self: &Arc<Self>, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() || self.try_quick(&text) {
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
        let owner = self.clone();
        let live = audio.is_some();
        let request = if live { "Live voice".to_string() } else { task.clone() };
        let forward = tauri::async_runtime::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let reply = match &ev {
                    AgentEvent::RunFinished { ok: true, summary, .. } => Some(summary),
                    AgentEvent::AssistantMessage { text } if live && owner.settings.read().continuous_live => Some(text),
                    _ => None,
                };
                if let Some(reply) = reply {
                    if let Err(e) = owner.memory.lock().record(&request, reply) {
                        owner.set_notice(format!("Could not save memory: {e}"));
                    }
                }
                let _ = app.emit("agent", &ev);
            }
        });

        if audio.is_none() && self.settings.read().model.is_empty() {
            if let Err(e) = self.refresh_models().await {
                let _ = tx.send(AgentEvent::Error { message: format!("Couldn't load models: {e}") });
            }
        }
        let mut settings = self.settings.read().clone();
        settings.recall = self.memory.lock().context();
        self.agent.update_settings(settings);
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

    /// Esc pressed twice within a second: stop the agent and end any voice session. When
    /// nothing is running, only silence speech, so Esc in other apps keeps its meaning.
    pub fn escape_stop(&self) {
        // Background wake-phrase listening is a setting, not a session; it keeps running.
        let session = self.platform.voice.is_listening() && !self.settings.read().always_listening;
        if self.agent.is_running() || self.live.lock().is_some() || session {
            self.stop();
            let _ = self.app.emit("awake", false);
        } else {
            self.platform.voice.stop_speaking();
        }
    }

    fn install_voice_sink(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let awake = Mutex::new(None::<std::time::Instant>);
        let speaking = AtomicBool::new(false);
        // A simple command in a partial transcript runs once the hypothesis has been stable
        // briefly (the speaker paused), without waiting for the recognizer's end-of-phrase
        // silence. `generation` cancels a pending run when speech continues; `done` keeps the
        // final transcript of the same words from running it twice.
        let early = Arc::new(Mutex::new((0u64, None::<String>)));
        self.platform.voice.set_sink(Arc::new(move |ev: VoiceEvent| {
            let Some(core) = weak.upgrade() else { return };
            if let VoiceEvent::Speaking(value) = &ev {
                speaking.store(*value, Ordering::SeqCst);
            }
            let gated = {
                let s = core.settings.read();
                s.always_listening && s.wake_word && !core.ptt_held.load(Ordering::SeqCst)
            };
            if matches!(&ev, VoiceEvent::Listening(false)) { *awake.lock() = None; }
            if gated && matches!(&ev, VoiceEvent::Partial(_) | VoiceEvent::Final(_)) {
                if !core.platform.voice.is_listening() { return; }
            } else {
                let _ = core.app.emit("voice", &ev);
            }
            if core.live.lock().is_some() { return; }
            if matches!(ev, VoiceEvent::Listening(true)) { core.prewarm(); }
            if let VoiceEvent::Partial(text) = &ev {
                let generation = { let mut e = early.lock(); e.0 += 1; e.0 };
                let now = std::time::Instant::now();
                let candidate = if speaking.load(Ordering::SeqCst) {
                    None
                } else if gated {
                    parachute_core::presence::after_wake(text)
                        .or_else(|| awake.lock().is_some_and(|d| d > now).then_some(text.as_str()))
                } else {
                    Some(text.as_str())
                };
                // One word ("pause", "back") is too easily overheard to act on before the phrase ends.
                let phrase = |c: &&str| parachute_core::quick::normalize(c).contains(' ');
                if let Some(command) = candidate.filter(|c| phrase(c) && core.quick_allowed() && parachute_core::quick::parse(c, None).is_some()) {
                    let (command, early, weak) = (command.to_owned(), early.clone(), weak.clone());
                    std::thread::spawn(move || {
                        std::thread::sleep(EARLY_COMMAND_PAUSE);
                        let Some(core) = weak.upgrade() else { return };
                        {
                            let mut e = early.lock();
                            if e.0 != generation { return; }
                            e.1 = Some(parachute_core::quick::normalize(&command));
                        }
                        core.try_quick(&command);
                    });
                }
            }
            if let VoiceEvent::Final(text) = ev {
                let ran_early = { let mut e = early.lock(); e.0 += 1; e.1.take() };
                let ran_early = |message: &str| ran_early.as_deref() == Some(parachute_core::quick::normalize(message).as_str());
                if !core.is_ready() { return; }
                if gated {
                    let mut until = awake.lock();
                    let now = std::time::Instant::now();
                    let command = parachute_core::presence::after_wake(&text);
                    if command.is_none() && (speaking.load(Ordering::SeqCst)
                        || !until.is_some_and(|deadline| deadline > now)) { return; }
                    *until = Some(now + std::time::Duration::from_secs(30));
                    let message = command.unwrap_or(&text);
                    if command.is_some() {
                        core.platform.voice.stop_speaking();
                        crate::window::set_layout(&core.app, &core, "panel");
                        crate::window::focus_main(&core.app);
                    }
                    if message.trim_end_matches(['.', '!', '?']).eq_ignore_ascii_case("go to sleep") {
                        *until = None;
                        let _ = core.app.emit("awake", false);
                        return;
                    }
                    let _ = core.app.emit("awake", true);
                    if !message.is_empty() && !ran_early(message) { core.submit(message.to_owned()); }
                } else if !ran_early(&text) {
                    core.submit(text);
                }
            }
        }));
    }
}
