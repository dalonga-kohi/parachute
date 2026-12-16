import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type CursorMode = "restore" | "follow";

export interface Settings {
  model: string;
  reasoning_effort: string;
  service_tier: string;
  max_image_edge: number;
  jpeg_quality: number;
  image_detail: string;
  include_ui_tree: boolean;
  settle_quiet_ms: number;
  settle_max_ms: number;
  max_steps: number;
  monitor: number;
  cursor_mode: CursorMode;
  voice_replies: boolean;
  always_listening: boolean;
  wake_word: boolean;
  continuous_live: boolean;
  expressive_voice: boolean;
  mcp_executable: string;
  mcp_args: string[];
  mcp_allowed: string[];
  speech_language: string;
  hotkey_toggle_window: string;
  hotkey_push_to_talk: string;
  hotkey_stop: string;
  use_api_key: boolean;
  prefer_websocket: boolean;
  review_sensitive: boolean;
  user_takeover: boolean;
  pointer_tolerance: "sensitive" | "standard" | "controller";
  local_commands: boolean;
  minimal_hud: boolean;
}

export interface Account {
  client_id: string;
  email: string;
  subject: string;
  plan_usage: boolean;
  active: boolean;
}

export interface ModelInfo {
  slug: string;
  display_name: string;
}

export interface AppState {
  account: Account | null;
  has_api_key: boolean;
  ready: boolean;
  models: ModelInfo[];
  model: string;
  settings: Settings;
  running: boolean;
  listening: boolean;
  signing_in: boolean;
  notice: string | null;
  dock: Dock;
}

/** Side of the window the rail is on; the panel opens on the other side. */
export type Dock = "left" | "right";

export type AgentEvent =
  | { type: "live_ready" }
  | { type: "run_started"; task: string }
  | { type: "status"; text: string }
  | { type: "assistant_delta"; text: string }
  | { type: "assistant_message"; text: string }
  | { type: "action_started"; summary: string }
  | { type: "action_finished"; summary: string; ok: boolean; ms: number }
  | { type: "observation"; seq: number; width: number; height: number; elements: number; bytes: number }
  | { type: "step_timing"; step: number; model_first_token_ms: number; model_total_ms: number; act_ms: number; observe_ms: number }
  | { type: "usage"; input_tokens: number; output_tokens: number }
  | { type: "error"; message: string }
  | { type: "run_finished"; summary: string; steps: number; ok: boolean };

export type VoiceEvent =
  | { type: "listening"; data: boolean }
  | { type: "partial"; data: string }
  | { type: "sound"; data: string }
  | { type: "final"; data: string }
  | { type: "speaking"; data: boolean }
  | { type: "error"; data: string };

/** "orb" and "hud" are the minimal HUD: the blob alone, and the blob with its prompt. */
export type Layout = "rail" | "panel" | "settings" | "orb" | "hud";

export interface ScreenInfo { index: number; primary: boolean; rect: { w: number; h: number } }

export interface Notebook { enabled: boolean; personal: string; project: string; notes: Record<string, string>; turns: { project: string; request: string; reply: string }[] }

export const api = {
  memory: () => invoke<Notebook>("get_memory"),
  saveMemory: (book: Notebook) => invoke<void>("save_memory", { book }),
  discover: (executable: string, args: string[]) => invoke<string[]>("discover_mcp", { executable, args }),
  shortcut: (target: string, query: string) => invoke<void>("shortcut", { target, query }),
  listMonitors: () => invoke<ScreenInfo[]>("list_monitors"),
  getState: () => invoke<AppState>("get_state"),
  signIn: () => invoke<AppState>("sign_in"),
  cancelSignIn: () => invoke<void>("cancel_sign_in"),
  signOut: () => invoke<AppState>("sign_out"),
  listModels: () => invoke<ModelInfo[]>("list_models"),
  setModel: (model: string) => invoke<void>("set_model", { model }),
  liveTask: (id: string) => invoke<void>("live_task", { id }),
  // Raw IPC body: 2400 bytes per 50 ms instead of a JSON array of numbers.
  liveAudio: (id: string, pcm: ArrayBuffer) => invoke<void>("live_audio", pcm, { headers: { "x-live-session": id } }),
  runTask: (text: string) => invoke<void>("run_task", { text }),
  steer: (text: string) => invoke<void>("steer", { text }),
  stop: () => invoke<void>("stop"),
  reset: () => invoke<void>("reset"),
  saveSettings: (settings: Settings) => invoke<AppState>("save_settings", { settings }),
  setApiKey: (key: string | null) => invoke<AppState>("set_api_key", { key }),
  voiceStart: () => invoke<void>("voice_start"),
  voiceStop: () => invoke<void>("voice_stop"),
  setLayout: (layout: Layout) => invoke<void>("set_layout", { layout }),
  hide: () => invoke<void>("hide_window"),
};

export function on<T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> {
  return listen<T>(event, (e) => cb(e.payload));
}

export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}
