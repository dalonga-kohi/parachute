//! The computer-use agent loop.

use crate::config::Settings;
use crate::openai::ModelClient;
use crate::platform::Platform;
use crate::types::AgentEvent;
use crate::Result;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

pub struct Agent {
    _todo: (),
}

impl Agent {
    pub fn new(platform: Platform, client: Arc<ModelClient>, settings: Settings) -> Arc<Self> {
        let _ = (platform, client, settings);
        todo!()
    }
    pub fn update_settings(&self, settings: Settings) {
        let _ = settings;
        todo!()
    }
    /// Replace the model client (after sign-in / account switch / API-key toggle).
    pub fn set_client(&self, client: Arc<ModelClient>) {
        let _ = client;
        todo!()
    }
    /// Run one task to completion (or cancel). Conversation context carries over between tasks
    /// until `reset_conversation`. Returns Err only for setup failures; run errors are emitted as events.
    pub async fn run(self: &Arc<Self>, task: String, events: UnboundedSender<AgentEvent>) -> Result<()> {
        let _ = (task, events);
        todo!()
    }
    /// Add user guidance to the running task (mid-turn steering). Returns false if nothing is running.
    pub fn steer(&self, text: String) -> bool {
        let _ = text;
        todo!()
    }
    pub fn cancel(&self) {
        todo!()
    }
    pub fn is_running(&self) -> bool {
        todo!()
    }
    pub fn reset_conversation(&self) {
        todo!()
    }
}
