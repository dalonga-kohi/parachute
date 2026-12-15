import { useCallback, useEffect, useRef, useState } from "react";
import { TooltipProvider } from "@/components/ui/tooltip";
import { Rail } from "@/components/rail";
import { CommandPanel } from "@/components/command-panel";
import { SettingsPanel } from "@/components/settings-panel";
import type { Activity } from "@/components/status-ring";
import { api, errText, on, type AgentEvent, type AppState, type Dock, type Layout, type Settings, type VoiceEvent } from "@/lib/api";
import { startWindowDrag } from "@/lib/window-drag";
import { cn } from "@/lib/utils";

export default function App() {
  const [state, setState] = useState<AppState | null>(null);
  const [layout, setLayoutState] = useState<Layout>("rail");
  const [activity, setActivity] = useState<Activity>("idle");
  const [narration, setNarration] = useState("");
  const [previous, setPrevious] = useState("");
  const [detail, setDetail] = useState("");
  const [error, setError] = useState("");
  const [partial, setPartial] = useState("");
  const streaming = useRef(false);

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
          case "run_started":
            setError("");
            setActivity("thinking");
            setDetail("");
            setState((s) => (s ? { ...s, running: true } : s));
            break;
          case "status":
            setDetail(ev.text);
            break;
          case "assistant_delta":
            if (!streaming.current) {
              streaming.current = true;
              setNarration((cur) => {
                if (cur) setPrevious(cur);
                return ev.text;
              });
            } else {
              setNarration((cur) => cur + ev.text);
            }
            break;
          case "assistant_message":
            streaming.current = false;
            pushNarration(ev.text);
            break;
          case "action_started":
            streaming.current = false;
            setActivity("acting");
            setDetail(ev.summary);
            break;
          case "action_finished":
            setActivity("thinking");
            break;
          case "error":
            setError(ev.message);
            setActivity("error");
            break;
          case "run_finished":
            streaming.current = false;
            setDetail("");
            setActivity(ev.ok ? "idle" : "error");
            if (ev.summary) pushNarration(ev.summary);
            setState((s) => (s ? { ...s, running: false } : s));
            break;
        }
      }),
      on<VoiceEvent>("voice", (ev) => {
        if (ev.type === "listening") {
          setState((s) => (s ? { ...s, listening: ev.data } : s));
          if (!ev.data) setPartial("");
        } else if (ev.type === "partial") setPartial(ev.data);
        else if (ev.type === "final") setPartial("");
        else if (ev.type === "error") setError(ev.data);
      }),
    ];
    return () => subs.forEach((p) => p.then((u) => u()));
  }, [refresh, pushNarration]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (layout === "settings") setLayout("panel");
        else if (layout === "panel") setLayout("rail");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [layout, setLayout]);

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
  const currentActivity: Activity = state.listening && activity === "idle" ? "listening" : activity;
  const left = state.dock === "left";

  return (
    <TooltipProvider delayDuration={500}>
      <div
        className={cn("flex h-full w-full items-start justify-end gap-3 p-2", left && "flex-row-reverse")}
        onPointerDown={startWindowDrag}
      >
        <div
          className={cn(
            "glass grain relative min-w-0 flex-1 overflow-hidden rounded-[28px] transition-[opacity,transform] duration-300 ease-out",
            layout === "settings" ? "h-full" : "max-h-full",
            panelOpen
              ? "translate-x-0 opacity-100"
              : cn("pointer-events-none opacity-0", left ? "-translate-x-6" : "translate-x-6"),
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
              signedIn={signedIn}
              signingIn={state.signing_in}
              running={state.running}
              narration={narration}
              previous={previous}
              detail={detail}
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
          listening={state.listening}
          canListen={signedIn}
          onGlyph={() => setLayout(panelOpen ? "rail" : "panel")}
          onMic={() => call(() => (state.listening ? api.voiceStop() : api.voiceStart()))}
          onStop={() => call(() => api.stop())}
          settingsOpen={layout === "settings"}
          onSettings={() => setLayout(layout === "settings" ? "panel" : "settings")}
          dock={state.dock}
        />
      </div>
    </TooltipProvider>
  );
}
