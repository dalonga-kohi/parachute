/// The command after a leading "hey Parachute", if the user still says it. Match a leading phrase only, including punctuation inserted by dictation.
pub fn after_wake(text: &str) -> Option<&str> {
    let separator = |c: char| c.is_whitespace() || c.is_ascii_punctuation();
    let mut rest = text.trim_start_matches(separator);
    for word in ["hey", "parachute"] {
        let n = rest.find(separator).unwrap_or(rest.len());
        if !rest[..n].eq_ignore_ascii_case(word) { return None; }
        rest = rest[n..].trim_start_matches(separator);
    }
    Some(rest)
}

#[test]
fn wake_is_a_complete_prefix() {
    assert_eq!(after_wake("Hey, Parachute! Open VS Code"), Some("Open VS Code"));
    assert_eq!(after_wake("hey parachute."), Some(""));
    assert_eq!(after_wake("hey parachutes"), None);
    assert_eq!(after_wake("say hey parachute"), None);
}

/// Decides whether pointer samples are the user moving the mouse, by tolerance mode:
/// "sensitive" (5 px), "standard" (10 px) or "controller" (16 px). Movement is measured from
/// an anchor. In controller mode the anchor follows slow stick drift (25 px/s), but never more
/// than 64 px from where it started, so a series of small moves cannot hide a takeover.
#[derive(Clone, Debug)]
pub struct PointerWatch {
    limit: f64,
    follow_drift: bool,
    state: Option<((f64, f64), (f64, f64), u64)>,
}

impl PointerWatch {
    const DRIFT_PER_SEC: f64 = 25.0;
    const DRIFT_MAX: f64 = 64.0;

    pub fn new(mode: &str) -> Self {
        let limit = match mode {
            "sensitive" => 5.0,
            "controller" => 16.0,
            _ => 10.0,
        };
        Self { limit, follow_drift: mode == "controller", state: None }
    }

    /// Start measuring from `p` (after the agent moved the pointer itself).
    pub fn reset(&mut self, p: (i32, i32), now_ms: u64) {
        let p = (p.0 as f64, p.1 as f64);
        self.state = Some((p, p, now_ms));
    }

    /// True when this sample means the user moved the mouse.
    pub fn sample(&mut self, p: (i32, i32), now_ms: u64) -> bool {
        let Some((anchor, origin, at)) = self.state else {
            self.reset(p, now_ms);
            return false;
        };
        let q = (p.0 as f64, p.1 as f64);
        let dist = |a: (f64, f64)| ((q.0 - a.0).powi(2) + (q.1 - a.1).powi(2)).sqrt();
        let offset = dist(anchor);
        if offset > self.limit || (self.follow_drift && dist(origin) > Self::DRIFT_MAX) {
            self.reset(p, now_ms);
            return true;
        }
        let mut anchor = anchor;
        if self.follow_drift && offset > 0.0 {
            let allowance = now_ms.saturating_sub(at).min(150) as f64 / 1000.0 * Self::DRIFT_PER_SEC;
            let f = (allowance / offset).min(1.0);
            anchor = (anchor.0 + (q.0 - anchor.0) * f, anchor.1 + (q.1 - anchor.1) * f);
        }
        self.state = Some((anchor, origin, now_ms));
        false
    }
}

#[test]
fn pointer_tolerance_modes() {
    let mut standard = PointerWatch::new("standard");
    assert!(!standard.sample((0, 0), 0));
    assert!(!standard.sample((6, 6), 10));
    assert!(standard.sample((9, 9), 20));
    let mut sensitive = PointerWatch::new("sensitive");
    sensitive.sample((0, 0), 0);
    assert!(sensitive.sample((6, 0), 10));

    // Slow drift of 1 px every 100 ms (10 px/s) never counts as a takeover...
    let mut controller = PointerWatch::new("controller");
    let mut moved = false;
    for i in 0..60 {
        moved |= controller.sample((i, 0), i as u64 * 100);
    }
    assert!(!moved);
    // ...until it adds up past the 64 px cap.
    let mut moved = false;
    for i in 60..80 {
        moved |= controller.sample((i, 0), i as u64 * 100);
    }
    assert!(moved);
    // A quick 20 px flick still does.
    let mut flick = PointerWatch::new("controller");
    flick.sample((0, 0), 0);
    assert!(flick.sample((20, 0), 16));
}
