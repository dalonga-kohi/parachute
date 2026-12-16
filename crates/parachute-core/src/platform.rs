//! Traits implemented by the OS layer (`parachute-win` on Windows). All methods are
//! synchronous and must be cheap to call from any thread; implementations do their own
//! threading (e.g. a dedicated capture thread, an STA thread for UI Automation, an overlay
//! message loop thread). The agent calls them from `tokio::task::spawn_blocking`.

use crate::types::*;
use crate::Result;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Continuous screen capture. Implementations keep capturing in the background
/// (DXGI Desktop Duplication at display refresh rate) so `latest()` is instant.
pub trait ScreenSource: Send + Sync {
    fn monitors(&self) -> Vec<MonitorInfo>;
    /// Select which monitor is captured (index into `monitors()`).
    fn set_monitor(&self, index: usize) -> Result<()>;
    /// The newest frame. Never blocks for long (waits for the very first frame at most ~500 ms).
    fn latest(&self) -> Result<Arc<Frame>>;
    /// Block until a frame with `seq > since_seq` exists or `timeout` elapses.
    fn wait_change(&self, since_seq: u64, timeout: Duration) -> Result<Option<Arc<Frame>>>;

    /// Current change sequence number. Implementations with lazy readback should override this
    /// so it never touches pixels; the default reads a frame.
    fn current_seq(&self) -> Result<u64> {
        Ok(self.latest()?.seq)
    }

    /// Sequence that has already stayed unchanged for the given duration, if known.
    /// Used only before the first action. After input a new quiet window is required.
    fn stable_seq(&self, _quiet: Duration) -> Option<u64> {
        None
    }

    /// Like [`wait_change`](Self::wait_change) but returns only the new sequence number, so
    /// implementations with lazy readback can skip copying pixels nobody will look at.
    fn wait_seq(&self, since_seq: u64, timeout: Duration) -> Result<Option<u64>> {
        Ok(self.wait_change(since_seq, timeout)?.map(|f| f.seq))
    }

    /// Wait until the screen has been unchanged for `quiet` (or `max` elapsed) and return the newest frame.
    /// Used after actions so the model sees the settled UI, without fixed sleeps.
    /// Settling only tracks sequence numbers; pixels are read back once, at the end.
    fn wait_settled(&self, quiet: Duration, max: Duration) -> Result<Arc<Frame>> {
        let mut seq = self.current_seq()?;
        let deadline = Instant::now() + max;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match self.wait_seq(seq, quiet.min(deadline - now))? {
                Some(s) => seq = s,
                None => break, // quiet for `quiet`
            }
        }
        self.latest()
    }
}

/// Mouse/keyboard/element actions.
pub trait InputDriver: Send + Sync {
    fn execute(&self, action: &Action) -> Result<ActionReport>;
    fn set_cursor_mode(&self, mode: CursorMode);
    /// The user's real cursor position.
    fn user_cursor(&self) -> Point;
    /// When the user last moved the mouse, clicked or typed outside Parachute's own windows.
    /// Input that Parachute injects itself is never counted. None = unknown or never.
    fn last_user_input(&self) -> Option<Instant> {
        None
    }
    /// Running count of physical Esc presses (to cancel a review pause).
    fn escape_presses(&self) -> u64 {
        0
    }
    /// "sensitive", "standard" or "controller" (see `Settings::pointer_tolerance`).
    fn set_pointer_tolerance(&self, _mode: &str) {}
}

/// UI Automation tree access (foreground window).
pub trait UiAutomation: Send + Sync {
    /// Snapshot the foreground window's actionable elements. Element ids are valid until the next call.
    fn snapshot(&self, opts: &SnapshotOptions) -> Result<UiSnapshot>;
    /// Visible top-level windows in z-order (topmost first).
    fn windows(&self) -> Result<Vec<WindowInfo>>;
}

/// Always-on-top, click-through, capture-excluded overlay: the agent's own cursor and drawings.
pub trait Overlay: Send + Sync {
    /// Glide the agent cursor to `pos` (animated ~120 ms) and show `state`.
    fn agent_cursor(&self, pos: Point, state: CursorState);
    fn hide_agent_cursor(&self);
    /// Ripple effect at a click point.
    fn click_ripple(&self, pos: Point, button: MouseButton);
    /// Small caption next to the agent cursor (e.g. "Typing…"); None hides it.
    fn caption(&self, text: Option<&str>);
    fn draw(&self, annotation: Annotation);
    /// Remove one annotation by id, or all when None.
    fn clear(&self, id: Option<&str>);
    /// Thin glowing border around the screen while the agent is active.
    fn set_active_border(&self, on: bool);
}

pub type VoiceSink = Arc<dyn Fn(VoiceEvent) + Send + Sync>;

/// Local speech-to-text and text-to-speech (no audio is sent to the model).
pub trait Voice: Send + Sync {
    fn set_sink(&self, sink: VoiceSink);
    /// Start continuous recognition; emits Partial/Final events.
    fn start_listening(&self) -> Result<()>;
    fn stop_listening(&self);
    /// End push-to-talk and decode buffered audio. Emergency stops discard it.
    fn finish_listening(&self) { self.stop_listening(); }
    fn is_listening(&self) -> bool;
    /// Speak asynchronously, interrupting anything currently being spoken.
    fn speak(&self, text: &str) -> Result<()>;
    fn set_expressive(&self, _enabled: bool) {}
    fn stop_speaking(&self);
}

/// At-rest protection for secrets (DPAPI on Windows).
pub trait SecretProtector: Send + Sync {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>>;
    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>>;
}

/// Everything the agent needs from the OS.
#[derive(Clone)]
pub struct Platform {
    pub screen: Arc<dyn ScreenSource>,
    pub input: Arc<dyn InputDriver>,
    pub ui: Arc<dyn UiAutomation>,
    pub overlay: Arc<dyn Overlay>,
    pub voice: Arc<dyn Voice>,
    pub secrets: Arc<dyn SecretProtector>,
}

/// No-op / synthetic implementations for non-Windows development and tests.
pub mod null {
    use super::*;
    use parking_lot::Mutex;

    pub struct NullScreen {
        frame: Arc<Frame>,
    }
    impl NullScreen {
        pub fn new(width: u32, height: u32) -> Self {
            let bgra = vec![0x30u8; (width * height * 4) as usize];
            Self {
                frame: Arc::new(Frame {
                    width,
                    height,
                    stride: width * 4,
                    bgra: Arc::new(bgra),
                    origin: Point::default(),
                    seq: 1,
                    captured_at: Instant::now(),
                    cursor: None,
                }),
            }
        }
    }
    impl ScreenSource for NullScreen {
        fn monitors(&self) -> Vec<MonitorInfo> {
            vec![MonitorInfo {
                index: 0,
                name: "null".into(),
                rect: Rect::new(0, 0, self.frame.width as i32, self.frame.height as i32),
                primary: true,
                scale: 1.0,
            }]
        }
        fn set_monitor(&self, _index: usize) -> Result<()> {
            Ok(())
        }
        fn latest(&self) -> Result<Arc<Frame>> {
            Ok(self.frame.clone())
        }
        fn wait_change(&self, _since: u64, timeout: Duration) -> Result<Option<Arc<Frame>>> {
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            Ok(None)
        }
    }

    #[derive(Default)]
    pub struct NullInput {
        pub log: Mutex<Vec<Action>>,
    }
    impl InputDriver for NullInput {
        fn execute(&self, action: &Action) -> Result<ActionReport> {
            self.log.lock().push(action.clone());
            Ok(ActionReport { ok: true, note: "null".into(), elapsed_ms: 0 })
        }
        fn set_cursor_mode(&self, _mode: CursorMode) {}
        fn user_cursor(&self) -> Point {
            Point::default()
        }
    }

    pub struct NullUi;
    impl UiAutomation for NullUi {
        fn snapshot(&self, _opts: &SnapshotOptions) -> Result<UiSnapshot> {
            Ok(UiSnapshot::default())
        }
        fn windows(&self) -> Result<Vec<WindowInfo>> {
            Ok(vec![])
        }
    }

    pub struct NullOverlay;
    impl Overlay for NullOverlay {
        fn agent_cursor(&self, _pos: Point, _state: CursorState) {}
        fn hide_agent_cursor(&self) {}
        fn click_ripple(&self, _pos: Point, _button: MouseButton) {}
        fn caption(&self, _text: Option<&str>) {}
        fn draw(&self, _a: Annotation) {}
        fn clear(&self, _id: Option<&str>) {}
        fn set_active_border(&self, _on: bool) {}
    }

    pub struct NullVoice;
    impl Voice for NullVoice {
        fn set_sink(&self, _sink: VoiceSink) {}
        fn start_listening(&self) -> Result<()> {
            anyhow::bail!("voice is not available on this platform")
        }
        fn stop_listening(&self) {}
        fn is_listening(&self) -> bool {
            false
        }
        fn speak(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn stop_speaking(&self) {}
    }

    /// Stores secrets unchanged. Only for non-Windows development.
    pub struct PlainSecrets;
    impl SecretProtector for PlainSecrets {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>> {
            Ok(plain.to_vec())
        }
        fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>> {
            Ok(sealed.to_vec())
        }
    }

    pub fn platform() -> Platform {
        Platform {
            screen: Arc::new(NullScreen::new(1920, 1080)),
            input: Arc::new(NullInput::default()),
            ui: Arc::new(NullUi),
            overlay: Arc::new(NullOverlay),
            voice: Arc::new(NullVoice),
            secrets: Arc::new(PlainSecrets),
        }
    }
}
