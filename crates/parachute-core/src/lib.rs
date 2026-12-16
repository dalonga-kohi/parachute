//! Parachute core: everything that is not Windows-specific.
//!
//! Layout:
//! - [`types`]    shared data types (actions, frames, UI snapshots, annotations, events)
//! - [`platform`] traits the OS layer implements (screen, input, UI automation, overlay, voice)
//! - [`config`]   persisted user settings
//! - [`auth`]     Sign in with ChatGPT (OAuth + PKCE, loopback, dynamic client registration)
//! - [`openai`]   Responses API client (WebSocket mode with HTTP/SSE fallback), model list
//! - [`frame`]    frame change detection, scaling and JPEG encoding
//! - [`agent`]    the computer-use agent loop, tool schema and system prompt

pub mod agent;
pub mod auth;
pub mod config;
pub mod frame;
pub mod openai;
pub mod platform;
pub mod types;

pub use anyhow::{Error, Result};
pub mod presence;
pub mod quick;
pub mod mcp;
