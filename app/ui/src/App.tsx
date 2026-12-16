import { useCallback, useEffect, useRef, useState } from "react";
import { TooltipProvider } from "@/components/ui/tooltip";
import { Rail } from "@/components/rail";
import { CommandPanel } from "@/components/command-panel";
import { SettingsPanel } from "@/components/settings-panel";
import { Hud, type HudKind, type HudMessage } from "@/components/hud";
import type { BlobState } from "@/components/blob";
import type { Activity } from "@/components/status-ring";
import { api, errText, on, type AgentEvent, type AppState, type Dock, type Layout, type Settings, type VoiceEvent } from "@/lib/api";
import { microphone } from "@/lib/live";
import { startWindowDrag } from "@/lib/window-drag";
import { cn } from "@/lib/utils";

/** "Hey Parachute …" before the wake word has been confirmed. */
const WAKE = /\b(hey|hi|ok|okay)?[,\s]*parachute\b/i;
/** A step does not replace your words or a reply sooner than this. */
const DWELL_MS = 1500;

export default function App() {
  const [state, setState] = useState<AppState | null>(null);
  const [layout, setLayoutState] = useState<Layout>("rail");
  const [awakeUntil, setAwakeUntil] = useState(0);
  const [speaking, setSpeaking] = useState(false);
  useEffect(() => {
    if (!awakeUntil) return;
    const id = window.setTimeout(() => setAwakeUntil(0), Math.max(0, awakeUntil - Date.now()));
    return () => clearTimeout(id);
  }, [awakeUntil]);
  const [activity, setActivity] = useState<Activity>("idle");
  const [narration, setNarration] = useState("");
  const [previous, setPrevious] = useState("");
  const [detail, setDetail] = useState("");
  const [timing, setTiming] = useState("");
  const [error, setError] = useState("");
  const [partial, setPartial] = useState("");
  // The HUD shows one line at a time: whichever of these spoke last.
  const [hudKind, setHudKind] = useState<HudKind | null>(null);
  const [heard, setHeard] = useState("");
  const [pulse, setPulse] = useState(0);
  const hud = useRef({ kind: null as HudKind | null, at: 0, timer: 0, speaking: false, gated: false, awake: false });
  const hudShow = useCallback(function show(kind: HudKind) {
    const h = hud.current;
    clearTimeout(h.timer);
    if (kind === "detail" && (h.kind === "bot" || h.kind === "you")) {
      const wait = DWELL_MS - (Date.now() - h.at);
      if (h.speaking || wait > 0) {
        h.timer = window.setTimeout(() => show("detail"), Math.max(wait, 400));
        return;
      }
    }
    h.kind = kind;
    h.at = Date.now();
    setHudKind(kind);
  }, []);
  const streaming = useRef(false);
  // Tokens arrive one event at a time; render them at most once per frame.
  const pendingDelta = useRef("");
  const deltaFrame = useRef(0);
  const flushDelta = useCallback(() => {
    if (deltaFrame.current) cancelAnimationFrame(deltaFrame.current);
    deltaFrame.current = 0;
    const text = pendingDelta.current;
    pendingDelta.current = "";
    if (text) setNarration((cur) => cur + text);
  }, []);
  const [phase, setPhase] = useState<"off" | "connecting" | "listening">("off");
  const live = phase !== "off";
  const levels = useRef<number[]>([]);
  const [switching, setSwitching] = useState(false);
  const active = useRef<{ controller: AbortController; start?: () => void } | null>(null);

  const endLive = useCallback(() => {
    const current = active.current;
    if (!current) return;
    active.current = null;
    current.controller.abort();
    setPhase("off");
    if (current.start) void api.stop().catch((e) => setError(errText(e)));
  }, []);

  const beginLive = async () => {
    if (active.current) return;
    const controller = new AbortController();
    active.current = { controller };
    setError("");
    levels.current = Array(16).fill(0);
    setPhase("connecting");
    const fail = (error: unknown) => {
      if (controller.signal.aborted) return;
      setError(errText(error));
      endLive();
    };
    try {
      const mic = await microphone(controller.signal, fail, (rms) => {
        levels.current.shift();
        levels.current.push(rms);
      });
      if (controller.signal.aborted) return;
      active.current = { controller, start: mic.start };
      await api.liveTask(mic.id);
    } catch (e) {
      fail(e);
    } finally {
      if (active.current?.controller === controller) {
        controller.abort();
        active.current = null;
        setPhase("off");
      }
    }
  };

  useEffect(() => {
    if (layout !== "panel") endLive();
    const hidden = () => { if (document.hidden) endLive(); };
    document.addEventListener("visibilitychange", hidden);
    window.addEventListener("pagehide", endLive);
    return () => {
      document.removeEventListener("visibilitychange", hidden);
      window.removeEventListener("pagehide", endLive);
    };
  }, [layout, endLive]);

  const refresh = useCallback(() => api.getState().then(setState).catch((e) => setError(errText(e))), []);

  const setLayout = useCallback((l: Layout) => {
    setLayoutState(l);
    api.setLayout(l).catch(() => {});
  }, []);

  const pushNarration = useCallback((text: string) => {
    setNarration((cur) => {
      if (cur && cur !== text) setPrevious(cur);
      return text;
    });
  }, []);

  useEffect(() => {
    refresh();
    const subs = [
      on<AppState>("state", setState),
      on<Layout>("layout", setLayoutState),
      on<Dock>("dock", (dock) => setState((s) => (s ? { ...s, dock } : s))),
      on<AgentEvent>("agent", (ev) => {
        switch (ev.type) {
          case "live_ready":
            if (active.current?.start) {
              active.current.start();
              setPhase("listening");
            }
            break;
          case "step_timing":
            setTiming(`Last step · model ${ev.model_total_ms} ms · actions ${ev.act_ms} ms · screen ${ev.observe_ms} ms`);
            break;
          case "run_started":
            setHeard(ev.task);
            hudShow("you");
            setTiming("");
            setError("");
            setActivity("thinking");
            setDetail("");
            setState((s) => (s ? { ...s, running: true } : s));
            break;
          case "status":
            setDetail(ev.text);
            if (ev.text !== "Live · listening") hudShow("detail");
            break;
          case "assistant_delta":
            hudShow("bot");
            if (!streaming.current) {
              streaming.current = true;
              flushDelta();
              setNarration((cur) => {
                if (cur) setPrevious(cur);
                return ev.text;
              });
            } else {
              pendingDelta.current += ev.text;
              deltaFrame.current ||= requestAnimationFrame(flushDelta);
            }
            break;
          case "assistant_message":
            streaming.current = false;
            pendingDelta.current = "";
            flushDelta();
            pushNarration(ev.text);
            hudShow("bot");
            break;
          case "action_started":
            streaming.current = false;
            flushDelta();
            setActivity("acting");
            setDetail(ev.summary);
            hudShow("detail");
            break;
          case "action_finished":
            setActivity("thinking");
            break;
          case "error":
            setError(ev.message);
            setActivity("error");
            hudShow("error");
            break;
          case "run_finished":
            streaming.current = false;
            flushDelta();
            setDetail("");
            setActivity(ev.ok ? "idle" : "error");
            clearTimeout(hud.current.timer);
            if (ev.summary) {
              pushNarration(ev.summary);
              hudShow("bot");
            } else if (hud.current.kind === "detail") hudShow(ev.ok ? "bot" : "error");
            setState((s) => (s ? { ...s, running: false } : s));
            break;
        }
      }),
      on<boolean>("awake", yes => setAwakeUntil(yes ? Date.now() + 30000 : 0)),
      on<VoiceEvent>("voice", (ev) => {
        const h = hud.current;
        // With the wake phrase on, the mic hears everything: only show speech meant for us.
        const forUs = (text: string) => !h.gated || h.awake || WAKE.test(text);
        if (ev.type === "speaking") { setSpeaking(ev.data); h.speaking = ev.data; }
        if (ev.type === "listening") {
          setState((s) => (s ? { ...s, listening: ev.data } : s));
          if (!ev.data) { setPartial(""); setAwakeUntil(0); }
        } else if (ev.type === "sound") {
          setHeard(`[${ev.data}]`);
          setPulse((n) => n + 1);
          hudShow("you");
        } else if (ev.type === "partial") {
          setPartial(ev.data);
          if (ev.data && forUs(ev.data)) {
            setPulse((n) => n + 1);
            hudShow("you");
          }
        } else if (ev.type === "final") {
          setPartial("");
          if (ev.data && forUs(ev.data)) { setHeard(ev.data); hudShow("you"); }
        } else if (ev.type === "error") {
          setError(ev.data);
          hudShow("error");
        }
      }),
    ];
    return () => {
      subs.forEach((p) => p.then((u) => u()));
      cancelAnimationFrame(deltaFrame.current);
    };
  }, [refresh, pushNarration, flushDelta, hudShow]);

  // With the minimal HUD on, the HUD takes the rail's place whenever the panel is closed.
  const hudMode = state?.settings.minimal_hud ?? false;
  const idle: Layout = hudMode ? "orb" : "rail";
  useEffect(() => {
    if (!state) return;
    if (hudMode && layout === "rail") setLayout("orb");
    if (!hudMode && (layout === "orb" || layout === "hud")) setLayout("rail");
  }, [state, hudMode, layout, setLayout]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!e.defaultPrevented && e.key === "Escape") {
        if (layout === "settings") setLayout("panel");
        else if (layout === "panel") setLayout(idle);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [layout, idle, setLayout]);

  const call = useCallback(
    async (fn: () => Promise<unknown>) => {
      try {
        setError("");
        const r = await fn();
        if (r && typeof r === "object" && "settings" in (r as object)) setState(r as AppState);
      } catch (e) {
        setError(errText(e));
      }
    },
    [],
  );

  if (!state) return null;

  const signedIn = state.ready;
  const panelOpen = layout !== "rail";
  const currentActivity: Activity = speaking ? "speaking" :
    ((state.listening && activity === "idle") || (phase === "listening" && detail === "Live · listening")) ? "listening" : activity;
  const left = state.dock === "left";

  const gated = state.settings.wake_word && state.settings.always_listening;
  const awake = awakeUntil > 0;
  hud.current.gated = gated;
  hud.current.awake = awake;
  const hearing = !!partial && (!gated || awake || WAKE.test(partial));
  // Always listening keeps the mic open; the blob only perks up when it is spoken to.
  const attentive = hearing || phase === "listening" || (state.listening && (gated ? awake : !state.settings.always_listening));
  const blob: BlobState = speaking ? "speaking" : activity === "error" ? "error" : activity === "acting" ? "acting"
    : activity === "thinking" ? "thinking" : attentive ? "listening" : "idle";
  const hudText = hudKind === "you" ? (hearing ? partial : heard) : hudKind === "bot" ? narration
    : hudKind === "detail" ? (detail === "Live · listening" ? "" : detail) : hudKind === "error" ? (error || state.notice || "") : "";
  const hudMessage: HudMessage | null = hudKind && hudText ? { kind: hudKind, text: hudText, live: hudKind === "you" && hearing } : null;
  const onMic = () => call(() => (state.listening ? api.voiceStop() : api.voiceStart()));
  const onStop = live ? endLive : () => call(() => api.stop());

  if (layout === "orb" || layout === "hud") {
    return (
      <TooltipProvider delayDuration={500}>
        <Hud
          layout={layout}
          onLayout={setLayout}
          blob={blob}
          level={levels}
          pulse={pulse}
          message={hudMessage}
          active={state.running || speaking || attentive}
          running={state.running}
          listening={state.listening}
          canListen={signedIn && !live}
          onOpen={() => setLayout("panel")}
          onMic={onMic}
          onStop={onStop}
          onSubmit={(t) => call(() => (state.running ? api.steer(t) : api.runTask(t)))}
        />
      </TooltipProvider>
    );
  }

  return (
    <TooltipProvider delayDuration={500}>
      <div
        className={cn("flex h-full w-full items-start justify-end gap-3 p-2", left && "flex-row-reverse")}
        onPointerDown={startWindowDrag}
      >
        <div
          className={cn(
            "glass grain relative min-w-0 flex-1 overflow-hidden rounded-[28px] transition-[opacity,transform,visibility] duration-300 ease-out",
            layout === "settings" ? "h-full" : "max-h-full overflow-y-auto",
            panelOpen
              ? "translate-x-0 opacity-100"
              : cn("pointer-events-none invisible opacity-0", left ? "-translate-x-6" : "translate-x-6"),
          )}
          aria-hidden={!panelOpen}
        >
          {layout === "settings" ? (
            <SettingsPanel
              state={state}
              onBack={() => setLayout("panel")}
              onSave={(s: Settings) => call(() => api.saveSettings(s))}
              onModel={(m) => call(async () => { await api.setModel(m); await refresh(); })}
              onSignIn={() => call(() => api.signIn())}
              onSignOut={() => call(() => api.signOut())}
              onApiKey={(k) => call(() => api.setApiKey(k))}
            />
          ) : (
            <CommandPanel
              settings={state.settings}
              saveTools={async s => setState(await api.saveSettings(s))}
              resetDisplay={() => { setPrevious(""); setNarration(""); setTiming(""); setError(""); }}
              signedIn={signedIn}
              signingIn={state.signing_in}
              running={state.running}
              live={live}
              ready={phase === "listening"}
              switching={switching}
              capture={{
                levels,
                monitor: state.settings.monitor,
                locked: switching || live || state.running,
                localMic: state.listening,
                speaking,
                wake: state.settings.wake_word && state.settings.always_listening,
                awake: awakeUntil > 0,
                onMonitor: async (monitor) => {
                  setSwitching(true);
                  try {
                    await call(() => api.saveSettings({ ...state.settings, monitor }));
                  } finally {
                    setSwitching(false);
                  }
                },
              }}
              allowLive={state.settings.use_api_key && !state.listening}
              onLive={live ? endLive : beginLive}
              narration={narration}
              previous={previous}
              detail={detail === "Live · listening" ? "" : detail}
              timing={timing}
              error={error || state.notice || ""}
              partial={partial}
              onSubmit={(t) => call(() => (state.running ? api.steer(t) : api.runTask(t)))}
              onSignIn={() => call(() => api.signIn())}
              onCancelSignIn={() => call(() => api.cancelSignIn())}
            />
          )}
        </div>

        <Rail
          activity={currentActivity}
          running={state.running}
          listening={state.listening || phase === "listening"}
          canListen={signedIn && !live}
          onGlyph={() => setLayout(panelOpen ? idle : "panel")}
          hud={hudMode ? blob : null}
          onMic={onMic}
          onStop={onStop}
          settingsOpen={layout === "settings"}
          onSettings={() => setLayout(layout === "settings" ? "panel" : "settings")}
          dock={state.dock}
        />
      </div>
    </TooltipProvider>
  );
}
