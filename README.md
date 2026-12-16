# Parachute

A realtime computer-use agent for Windows. You sign in with your ChatGPT account, say or type what you want, and the model operates your PC: it sees the screen, reads the UI, clicks, types, and draws on screen to show you things. The default model is GPT‑6.1 Terra, and any model your account lists can be chosen.

For personal use.

## Choosing a screen

Open the command panel and select **Screen 1** to see displays, their resolutions and the primary display. Choose the capture target before starting a task. The choice is saved by display index, so check it after reconnecting displays. Switching is locked during tasks and Live voice.

## Live voice (experimental)

In Settings, save an OpenAI API key with access to `gpt-realtime-2.1`, enable **Use API key instead** and turn off **Always listening**. Open the command panel, select **Start live voice**, allow microphone access and wait for **Live · Listening**. The waveform tracks microphone volume from the same audio packets sent to Live. Windows speech recognition has a separate listening indicator. Speak a short task. Speak again to interrupt or redirect it. **Stop live voice**, closing the panel or **Ctrl+Alt+Q** ends the session. Each session covers one task and lasts at most ten minutes.

Live voice sends microphone audio, screenshots of the selected monitor and the enabled UI Automation context to OpenAI. API charges apply, including audio and image usage. Keep sensitive windows off the shared monitor. The local microphone button and push-to-talk shortcut use Windows recognition outside Live mode.

One [Realtime WebSocket](https://developers.openai.com/api/docs/guides/realtime-conversations/) carries 50 ms audio packets, changed-screen previews at most once per second and tool calls. The agent sends a detailed control snapshot before the first decision and after actions requesting observation. Previews are individual JPEGs. A response already underway may only see them on the next turn. New speech interrupts pending work when detected. Input already sent to Windows cannot be undone. Live uses local speech synthesis for replies, and its conversation ends with the task.

## Standard mode

Typed tasks and locally recognized speech use the Responses API through ChatGPT sign-in or an API key. This mode sends text and images. Its performance depends on model choice, network latency and how quickly the target app responds.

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
- Speech recognition runs through Windows. Live voice sends microphone audio to OpenAI while active.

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
