//! Commands simple enough to run without the model: scrolling, paging, opening well-known
//! apps and folders, media keys. They answer in a few milliseconds instead of a model round
//! trip. Only a complete, unambiguous phrase matches. Anything else goes to the agent.

use crate::types::Action;

/// A command that runs locally.
#[derive(Clone, Debug, PartialEq)]
pub struct Quick {
    pub action: Action,
    /// Shown to the user, e.g. "Scrolled down".
    pub summary: String,
}

/// Wheel notches for a plain "scroll down".
const SCROLL: i32 = 5;

/// Lowercase, drop punctuation dictation adds, collapse spaces and polite filler.
pub fn normalize(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' { c.to_ascii_lowercase() } else { ' ' })
        .collect();
    let mut words: Vec<&str> = cleaned.split_whitespace().collect();
    while words.first().is_some_and(|w| matches!(*w, "please" | "can" | "could" | "you" | "now")) {
        words.remove(0);
    }
    while words.last().is_some_and(|w| matches!(*w, "please" | "now" | "thanks")) {
        words.pop();
    }
    words.join(" ")
}

fn keys(names: &[&str]) -> Action {
    Action::KeyCombo { keys: names.iter().map(|s| s.to_string()).collect() }
}

fn launch(target: &str) -> Action {
    Action::Launch { target: target.into(), args: None }
}

/// Things "open …" may name, with the shell target that opens them.
fn app(name: &str) -> Option<(&'static str, &'static str)> {
    let name = name.strip_prefix("the ").unwrap_or(name);
    let name = name.strip_suffix(" app").unwrap_or(name);
    Some(match name {
        "calculator" | "calc" => ("Calculator", "calc.exe"),
        "settings" | "windows settings" => ("Settings", "ms-settings:"),
        "display settings" => ("Display settings", "ms-settings:display"),
        "sound settings" => ("Sound settings", "ms-settings:sound"),
        "file explorer" | "files" | "explorer" => ("File Explorer", "explorer.exe"),
        "task manager" => ("Task Manager", "taskmgr.exe"),
        "notepad" => ("Notepad", "notepad.exe"),
        "paint" => ("Paint", "mspaint.exe"),
        "chrome" | "google chrome" => ("Chrome", "chrome"),
        "edge" | "microsoft edge" => ("Edge", "msedge"),
        "browser" | "web browser" => ("Browser", "https://www.google.com/"),
        "youtube" => ("YouTube", "https://www.youtube.com/"),
        "gmail" => ("Gmail", "https://mail.google.com/"),
        "google" => ("Google", "https://www.google.com/"),
        "netflix" => ("Netflix", "https://www.netflix.com/"),
        "word" | "microsoft word" => ("Word", "winword"),
        "excel" | "microsoft excel" => ("Excel", "excel"),
        "powerpoint" | "microsoft powerpoint" => ("PowerPoint", "powerpnt"),
        "outlook" => ("Outlook", "outlook"),
        "spotify" => ("Spotify", "spotify:"),
        "vs code" | "vscode" | "visual studio code" => ("VS Code", "vscode://"),
        "terminal" | "windows terminal" => ("Terminal", "wt.exe"),
        "command prompt" | "cmd" => ("Command Prompt", "cmd.exe"),
        "downloads" | "downloads folder" | "my downloads" => ("Downloads", "shell:Downloads"),
        "documents" | "documents folder" | "my documents" => ("Documents", "shell:Personal"),
        "desktop" | "desktop folder" => ("Desktop", "shell:Desktop"),
        "pictures" | "pictures folder" | "my pictures" => ("Pictures", "shell:My Pictures"),
        _ => return None,
    })
}

/// Parse a whole command. `at` is where a scroll should land (usually the user's cursor).
pub fn parse(text: &str, at: Option<crate::types::Point>) -> Option<Quick> {
    let t = normalize(text);
    let quick = |action, summary: &str| Some(Quick { action, summary: summary.into() });
    let scroll = |dy: i32, summary: &str| quick(Action::Scroll { at, dx: 0, dy }, summary);
    match t.as_str() {
        "scroll down" => return scroll(SCROLL, "Scrolled down"),
        "scroll up" => return scroll(-SCROLL, "Scrolled up"),
        "scroll down a bit" | "scroll down a little" => return scroll(2, "Scrolled down"),
        "scroll up a bit" | "scroll up a little" => return scroll(-2, "Scrolled up"),
        "scroll down more" | "scroll down a lot" => return scroll(12, "Scrolled down"),
        "scroll up more" | "scroll up a lot" => return scroll(-12, "Scrolled up"),
        "page down" | "next page" => return quick(keys(&["pagedown"]), "Paged down"),
        "page up" | "previous page" => return quick(keys(&["pageup"]), "Paged up"),
        "scroll to the top" | "go to the top" => return quick(keys(&["ctrl", "home"]), "Went to the top"),
        "scroll to the bottom" | "go to the bottom" => return quick(keys(&["ctrl", "end"]), "Went to the bottom"),
        "go back" | "back" => return quick(keys(&["alt", "left"]), "Went back"),
        "go forward" | "forward" => return quick(keys(&["alt", "right"]), "Went forward"),
        "new tab" | "open a new tab" | "open new tab" => return quick(keys(&["ctrl", "t"]), "Opened a new tab"),
        "next tab" => return quick(keys(&["ctrl", "tab"]), "Next tab"),
        "previous tab" => return quick(keys(&["ctrl", "shift", "tab"]), "Previous tab"),
        "mute" | "unmute" => return quick(keys(&["mute"]), "Toggled mute"),
        "volume up" | "louder" | "turn it up" => return quick(keys(&["volumeup"]), "Volume up"),
        "volume down" | "quieter" | "turn it down" => return quick(keys(&["volumedown"]), "Volume down"),
        "pause" | "play" | "pause music" | "play music" | "resume music" => {
            return quick(keys(&["playpause"]), "Play/pause");
        }
        "next song" | "next track" | "skip song" => return quick(keys(&["nexttrack"]), "Next track"),
        "previous song" | "previous track" => return quick(keys(&["prevtrack"]), "Previous track"),
        _ => {}
    }
    let rest = ["open ", "launch ", "start ", "show me ", "show "]
        .iter()
        .find_map(|verb| t.strip_prefix(verb))?;
    let (name, target) = app(rest)?;
    quick(launch(target), &format!("Opened {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Point;

    #[test]
    fn complete_phrases_match() {
        let at = Some(Point::new(5, 6));
        assert_eq!(parse("Scroll down.", at).unwrap().action, Action::Scroll { at, dx: 0, dy: SCROLL });
        assert_eq!(parse("please scroll up a bit", None).unwrap().summary, "Scrolled up");
        assert_eq!(parse("Open the calculator", None).unwrap().action, launch("calc.exe"));
        assert_eq!(parse("open Google Chrome!", None).unwrap().summary, "Opened Chrome");
        assert_eq!(parse("Can you open downloads", None).unwrap().action, launch("shell:Downloads"));
    }

    #[test]
    fn anything_more_goes_to_the_agent() {
        for t in [
            "scroll down to the comments",
            "open calculator and add 2 and 2",
            "open the door",
            "pause the video at 2 minutes",
            "what does this page say",
            "",
        ] {
            assert_eq!(parse(t, None), None, "{t}");
        }
    }
}
