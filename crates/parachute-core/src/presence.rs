/// Match a leading phrase only, including punctuation inserted by dictation.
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
