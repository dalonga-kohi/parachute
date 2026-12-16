# Parachute

A realtime computer-use agent for Windows. You sign in with your ChatGPT account, say or type what you want, and the model operates your PC: it sees the screen, reads the UI, clicks, types, and draws on screen to show you things. The default model is GPT‑6.1 Terra, and any model your account lists can be chosen.

For personal use.

## How it works, and what it can't match

OpenAI's Skydive streams live video and audio of your desktop to the model through infrastructure that outside apps can't use. Parachute instead uses the official *Sign in with ChatGPT* route for open-source apps, which accepts **text and images only** (no audio, no video, no hosted computer-use tool). Parachute gets close to Skydive's speed with these choices:

- **Continuous local capture.** Parachute watches screen changes while the UI settles and copies the final frame from the GPU. When the same frame is still current, it reuses the encoded screenshot and refreshes the list of controls. A watch that has already seen a full quiet period can skip a second wait.
- **UI Automation.** Parachute can interact with controls by ID and scroll partially visible items into view when the app supports it. Keyboard shortcuts and pointer input are available for custom interfaces.
- **Batched actions.** One model call can click, type and press keys in sequence. A key step can repeat up to 32 times, with cancellation checked between presses.
- **One persistent WebSocket** to the Responses API, with incremental turns and mid-turn steering, so you can redirect the model while it works.
- **Its own cursor.** The agent has a separate on-screen cursor. Your mouse is only borrowed for the instant of a real click, then put back.
- **Local speech recognition** (Windows speech) for voice commands. Replies can be spoken aloud.

There's no confirmation step: the agent runs fully autonomously. **Ctrl+Alt+Q** stops it immediately.

## Install

1. Download `parachute-windows-installers` from the latest successful [windows workflow run](../../actions/workflows/windows.yml).
2. Run the `.exe` (NSIS, per-user) or the `.msi` installer.
3. Start Parachute. A black rail appears at the right edge of the screen.

## First run

Click the parachute icon, then **Continue with ChatGPT**, and approve in your browser. Parachute is registered as an app on your account, and its use counts toward your plan's usage limits. You can manage it in ChatGPT under Settings → Usage. Your account's models are loaded, and Terra is selected automatically.

## Using it

| Shortcut | Action |
| --- | --- |
| Ctrl+Alt+Space | Open or close the command panel |
| Ctrl+Alt+V (hold) | Push to talk |
| Ctrl+Alt+Q | Stop everything |
| Esc | Close the panel |

Drag the rail (or any empty part of the panel) to move Parachute anywhere on screen. It remembers the spot, and the panel opens toward whichever side has more room.

Type or say a task. While the agent works, anything you send is added as guidance to the running task. You can change the shortcuts, model, voice options and screenshot detail in Settings (the gear icon).

## Privacy

- Screenshots and UI text go to OpenAI only while a task is running. Requests are sent with `store: false`.
- Parachute's own window and its overlay are excluded from screen capture, so the model never sees them.
- Credentials and the optional API key are encrypted with Windows DPAPI under `%APPDATA%\Parachute`.
- Speech recognition runs through Windows. No audio is sent to OpenAI.

## Troubleshooting

- **Voice doesn't start:** enable Windows Settings → Privacy & security → Speech → *Online speech recognition*, and allow microphone access for desktop apps.
- **Blank window:** install or repair the Microsoft Edge WebView2 Runtime.
- **"Plan usage is off":** you declined the permission during sign-in. Click Settings → Enable.
- **Usage limit reached:** check https://chatgpt.com/settings/usage. If you added an OpenAI API key in Settings, you can switch to that instead.
- **Logs:** `%APPDATA%\Parachute\parachute.log`.

## Build from source

Requirements: Windows 10 or 11, Rust (stable, MSVC), Node 22.

```powershell
npm ci --prefix app
npm ci --prefix app/ui
cd app
npx tauri dev      # run
npx tauri build    # installers in target/release/bundle
```

Layout: `crates/parachute-core` handles sign-in, the Responses client and the agent loop. `crates/parachute-win` handles capture, input, UI Automation, the overlay, voice and DPAPI. `app/` contains the Tauri shell and the React + shadcn/ui interface.
