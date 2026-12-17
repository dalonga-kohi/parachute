# Parachute

A realtime computer-use agent for Windows. You sign in with your ChatGPT account, say or type what you want, and the model operates your PC: it sees the screen, reads the UI, clicks, types, and draws on screen to show you things. The default model is GPT‑6.1 Terra, and any model your account lists can be chosen.

For personal use.

## Parachute 2.5

- **Much more accurate voice commands.** Local recognition now uses NVIDIA [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) through [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) instead of Whisper Tiny. It runs on the CPU at about the same speed (roughly 0.1 s per second of speech) and adds punctuation. It covers English and 24 other European languages, including Polish, German, French, Spanish, Ukrainian and Russian, and detects the language on its own. Languages outside that set, such as Japanese, are no longer recognized locally; use Live voice for them.
- **Natural reply voice.** Spoken replies use [Supertonic 3](https://huggingface.co/Supertone/supertonic-3), a local neural voice in 31 languages, including English and Polish. The first sentence starts after about 0.7 s and the rest is synthesized while it plays. Parachute detects the reply's language; short replies follow **Reply voice language**, then English. Replies in other languages, and replies before the voice has downloaded, use the Windows voice as before.
- **Models on first use.** The first time you turn on the mic, Parachute downloads the recognition model (about 490 MB). The first spoken reply starts the voice download (about 130 MB) in the background. Both come from the official sherpa-onnx releases, are checked against a pinned SHA-256 before unpacking and are kept in `%LOCALAPPDATA%\Parachute\models`. The HUD shows the recognition download. Commands spoken before it is ready are ignored.
- **No send countdown.** Steps that send, pay or delete run right away. The 3-second review and its setting are gone.
- **Speech language** is now **Reply voice language**. It sets the language of short replies and picks the Windows fallback voice.

## Parachute 2.4

- **Clicks, scrolling and app launches work again.** A batch that set `repeat` on anything but a key press was rejected with "repeat is only supported for key steps", so only key presses ran. `repeat` is now ignored where it does not apply (it still repeats key presses and scrolls, up to 32 times).
- **Opening sites and apps.** “youtube.com” and other bare addresses open in the browser. An app name Windows does not recognize is opened from Start search. “Open YouTube”, “open Gmail” and similar run instantly.
- **Clicks reach the app under Parachute.** The HUD, rail and panel are hidden from screenshots, so the model sometimes clicked through them (the address bar or a site's search box at the top centre). Parachute's own windows now let the agent's clicks, scrolls and drags through.
- **No fixed waits.** The model no longer adds “wait 3000 ms” pauses. Each step already waits for the screen to settle.
- **Full replies.** Answers are no longer cut to one line. The HUD shows the whole reply (scroll for long ones) and keeps it up longer, and the panel shows replies and errors in full.
- **No wake phrase.** “Hey Parachute” is gone. With Always listening on, everything you say is a command. Saying “Hey Parachute” first still works.

## Parachute 2.3

- **Offline voice commands.** The mic button, push-to-talk and Always listening use bundled [whisper.cpp](https://github.com/ggml-org/whisper.cpp) with quantized multilingual Whisper Tiny. Audio stays on the PC in these modes. Commands are submitted as text. Live voice is separate.
- **Language and speed.** Under Settings → Voice, leave Speech language blank for automatic detection across 99 languages. For faster short commands, enter a code such as `en`, `pl`, `es` or `ja` and restart. Recognition quality varies by language. Built-in shortcuts remain English. Local input pauses during spoken replies. Hold push-to-talk to interrupt a reply.
- **Sound hints.** The HUD labels likely claps and finger snaps while the local mic is open. This experimental detector uses impulse duration and energy. Keyboard clicks and other sharp sounds can fool it. Sound labels never run commands.
- **Message sending.** Custom tools now use the Parachute namespace to fix the reserved `computer.act` error.

## Features

- **Minimal HUD.** With the panel closed, Parachute is a blue blob at the top centre of the screen with a prompt under it. The prompt shows what you are saying, the step in progress or the reply, one at a time, then fades after a few quiet seconds (longer for long replies); hover the blob to bring it back. The blob changes with the app: calm when idle, swelling while you speak, swirling while it thinks and acts, pulsing while it talks, red on an error. Click the blob for the full panel; the blob at the top of the rail, or Esc, returns to the HUD. Drag the blob to move the HUD. Turn it off under Settings → Display → Minimal HUD to use the side rail instead.
- **Presence.** The rail animates while listening and speaking. Under Settings → Voice, Expressive speech adjusts Windows speech pitch and pacing using SSML with plain synthesis fallback. Enable Always listening for hands-free use: everything you say runs as a command, with no wake phrase. Recognition stays on until disabled.
- **Memory.** Open Memory in the command panel. Set preferences, select or type a project name, add notes and enable Remember conversations. Save memory applies edits and resets the current in-memory conversation. With recall enabled, the most recent 40 successful task summaries and requests are retained across projects, including Live assistant messages in continuous mode. Live audio is never stored in the notebook. The active project’s notes, personal preferences and up to six matching exchanges seed new sessions. Select a project in recent exchanges to switch back, then save. Removing an exchange takes effect on save. Disabling recall preserves the notebook. Erase all removes it. The file is DPAPI encrypted for the Windows user and shared across Parachute logins within that Windows profile.
- **Tools.** Open Tools for Windows shortcuts, media playback, VS Code and web, GitHub or Spotify searches. The model also has browser tab shortcuts for a focused browser. Search queries go to the corresponding website. VS Code requires its URL handler.
- **MCP.** In Tools → MCP server enter a trusted absolute executable path, with one argument per line. For Node servers use node.exe and the server script path as the first argument. Discovery launches the program. Review tool names and enable only tools you trust the agent to invoke autonomously. Save permissions. To revoke access, switch off all approved tools and save. This client supports a single local stdio server with a fresh process per request, a 20-second timeout and first-page discovery. Server output may go to the model. Never store secrets in arguments. They are saved in settings.json.

## Choosing a screen

Open the command panel and select **Screen 1** to see displays, their resolutions and the primary display. Choose the capture target before starting a task. The choice is saved by display index, so check it after reconnecting displays. Switching is locked during tasks and Live voice.

## Live voice (experimental)

In Settings, save an OpenAI API key with access to `gpt-realtime-2.1`, enable **Use API key instead** and turn off **Always listening**. Open the command panel, select **Start live voice**, allow microphone access and wait for **Live · Listening**. The waveform tracks microphone volume from the same audio packets sent to Live. Local recognition has a separate listening indicator. Speak a short task. Speak again to interrupt or redirect it. **Stop live voice**, closing the panel or **Ctrl+Alt+Q** ends the session. Sessions last at most ten minutes. With Continuous Live voice enabled, Parachute waits for new speech or typed guidance after each task. Microphone and screen sharing remain active between turns and API charges continue. With this setting off, Live ends after one task.

Live voice sends microphone audio, screenshots of the selected monitor and the enabled UI Automation context to OpenAI. API charges apply, including audio and image usage. Keep sensitive windows off the shared monitor. The local microphone button and push-to-talk shortcut use local Parakeet recognition outside Live mode.

One [Realtime WebSocket](https://developers.openai.com/api/docs/guides/realtime-conversations/) carries 50 ms audio packets, changed-screen previews at most once per second and tool calls. The agent sends a detailed control snapshot before the first decision and after actions requesting observation. Previews are individual JPEGs. A response already underway may only see them on the next turn. New speech interrupts pending work when detected. Input already sent to Windows cannot be undone. Live uses local speech synthesis for replies, and its realtime connection closes when the session ends.

## Standard mode

Typed tasks and locally recognized speech use the Responses API through ChatGPT sign-in or an API key. This mode sends text and images. Its performance depends on model choice, network latency and how quickly the target app responds.

- **Continuous local capture.** Parachute watches screen changes while the UI settles and copies the final frame from the GPU. When the same frame is still current, it reuses the encoded screenshot and refreshes the list of controls. A watch that has already seen a full quiet period can skip a second wait.
- **UI Automation.** Parachute can interact with controls by ID and scroll partially visible items into view when the app supports it. Keyboard shortcuts and pointer input are available for custom interfaces.
- **No repeated screenshots.** When the screen hasn't changed since the last observation, the model gets a note instead of the same image again.
- **Batched actions.** One model call can click, type and press keys in sequence. A key step can repeat up to 32 times, with cancellation checked between presses.
- **One persistent WebSocket** to the Responses API, with incremental turns and mid-turn steering, so you can redirect the model while it works.
- **Its own cursor.** The agent has a separate on-screen cursor. Your mouse is only borrowed for the instant of a real click, then put back.
- **Local speech recognition** (Parakeet TDT 0.6B v3) for voice commands. Replies can be spoken aloud.

The agent works on its own and does not pause before sending, paying or deleting. Two ways keep you in charge:

- **You come first.** Moving the mouse, clicking or typing outside Parachute pauses the agent. It resumes about a second after you stop and checks the screen again before acting. **Pointer tolerance** sets how far the mouse must move: Sensitive (5 px), Standard (10 px) or Controller, which ignores slow stick drift.
- **Esc twice** within a second, or **Ctrl+Alt+Q**, stops the task and ends a voice session.

Pausing for your input can be switched off in Settings → Control.

**Simple commands run instantly.** “Scroll down”, “page up”, “open calculator”, “open downloads”, “next tab”, “go back”, “volume up” and similar commands run on your PC without a model request or a screenshot, and need no sign-in when typed. Spoken commands of two or more words run as soon as you pause, before Windows finishes the phrase. While a task runs, everything you say is guidance for it instead. Turn this off with **Run simple commands instantly**.

## Install

1. Download `parachute-windows-installers` from the latest successful [windows workflow run](../../actions/workflows/windows.yml).
2. Run the `.exe` (NSIS, per-user) or the `.msi` installer.
3. Start Parachute. A blue blob appears at the top centre of the screen (or, with Minimal HUD off, a black rail at the right edge).

## First run

Click the parachute icon, then **Continue with ChatGPT**, and approve in your browser. Parachute is registered as an app on your account, and its use counts toward your plan's usage limits. You can manage it in ChatGPT under Settings → Usage. Your account's models are loaded, and Terra is selected automatically.

## Using it

| Shortcut | Action |
| --- | --- |
| Ctrl+Alt+Space | Open or close the command panel |
| Ctrl+Alt+V (hold) | Push to talk |
| Ctrl+Alt+Q | Stop everything |
| Esc twice (within 1 s) | Stop the task and end the voice session |
| Esc | Close the panel (back to the HUD) |

Drag the HUD's blob to move it; it remembers the spot. Drag the rail (or any empty part of the panel) to move Parachute anywhere on screen. It remembers the spot, and the panel opens toward whichever side has more room.

Type or say a task. While the agent works, anything you send is added as guidance to the running task. You can change the shortcuts, model, voice options and screenshot detail in Settings (the gear icon).

## Privacy

- Screenshots and UI text go to OpenAI during tasks and throughout an active Live session. Requests are sent with `store: false`.
- Parachute's own window and its overlay are excluded from screen capture, so the model never sees them.
- Credentials and the optional API key are encrypted with Windows DPAPI under `%APPDATA%\Parachute`.
- Local commands use offline speech recognition. Live voice sends microphone audio to OpenAI while active.

## Troubleshooting

- **Voice doesn't start:** allow microphone access for desktop apps and check your default recording device. The x64 local decoder requires AVX2, FMA, F16C and BMI2.
- **Blank window:** install or repair the Microsoft Edge WebView2 Runtime.
- **"Plan usage is off":** you declined the permission during sign-in. Click Settings → Enable.
- **Usage limit reached:** check https://chatgpt.com/settings/usage. If you added an OpenAI API key in Settings, you can switch to that instead.
- **Logs:** `%APPDATA%\Parachute\parachute.log`.

## Build from source

Requirements: Windows 10 or 11, Rust (stable, MSVC x64) and Node 22. The first build downloads the prebuilt static sherpa-onnx libraries, which use the static C runtime, so `.cargo/config.toml` builds the whole workspace with `+crt-static`. See [speech licenses](crates/parachute-win/speech/LICENSE.txt). `cargo test -p parachute-win -- --ignored` downloads the real models, checks a spoken command and plays a reply.

```powershell
npm ci --prefix app
npm ci --prefix app/ui
cd app
npx tauri dev      # run
npx tauri build    # installers in target/release/bundle
```

Layout: `crates/parachute-core` handles sign-in, the Responses client and the agent loop. `crates/parachute-win` handles capture, input, UI Automation, the overlay, voice and DPAPI. `app/` contains the Tauri shell and the React + shadcn/ui interface.
