import { CaptureRow, type CaptureProps } from "./capture-row";
import { useEffect, useRef, useState } from "react";
import { ArrowUp, Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/input";
import { Glyph } from "./glyph";

import { Companion } from "./companion";
import type { Settings } from "@/lib/api";

interface Props {
  settings: Settings;
  saveTools: (s: Settings) => Promise<void>;
  resetDisplay: () => void;
  signedIn: boolean;
  signingIn: boolean;
  running: boolean;
  live: boolean;
  ready: boolean;
  switching: boolean;
  capture: CaptureProps;
  allowLive: boolean;
  onLive: () => void;
  narration: string;
  previous: string;
  detail: string;
  timing: string;
  error: string;
  partial: string;
  onSubmit: (text: string) => void;
  onSignIn: () => void;
  onCancelSignIn: () => void;
}

export function CommandPanel(p: Props) {
  const [text, setText] = useState("");
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    ref.current?.focus();
  }, [p.signedIn]);

  // Auto-grow up to 4 lines. Measure again when the window resizes: the panel can mount
  // while the window is still HUD-sized, which wraps the placeholder.
  useEffect(() => {
    const grow = () => {
      const el = ref.current;
      if (!el) return;
      el.style.height = "0px";
      el.style.height = Math.min(el.scrollHeight, 96) + "px";
    };
    grow();
    window.addEventListener("resize", grow);
    return () => window.removeEventListener("resize", grow);
  }, [text]);

  if (!p.signedIn) {
    return (
      <div className="flex flex-col items-center justify-center gap-6 px-8 py-10 text-center">
        <Glyph className="size-10 text-white/90" />
        {p.signingIn ? (
          <div className="flex flex-col items-center gap-3">
            <p className="text-sm text-muted-foreground">Finish signing in in your browser</p>
            <Button variant="ghost" size="sm" onClick={p.onCancelSignIn}>
              Cancel
            </Button>
          </div>
        ) : (
          <Button variant="primary" size="lg" onClick={p.onSignIn} autoFocus>
            Continue with ChatGPT
          </Button>
        )}
        {p.error && <p className="text-xs text-destructive/80">{p.error}</p>}
      </div>
    );
  }

  const submit = () => {
    const t = text.trim();
    if (!t || p.switching) return;
    p.onSubmit(t);
    setText("");
  };

  return (
    <div className="command-panel flex flex-col gap-3 p-3">
      <div className="flex items-end gap-2 rounded-[22px] bg-white/6 py-2 pl-4 pr-2 focus-within:bg-white/9 transition-colors">
        <Textarea
          ref={ref}
          rows={1}
          value={text}
          placeholder={p.partial || (p.running ? "Add guidance…" : "Ask Parachute…")}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              submit();
            }
          }}
          className="py-1.5"
          aria-label="Task"
        />
        <Button
          variant="primary"
          size="icon-sm"
          onClick={submit}
          disabled={!text.trim() || p.switching}
          aria-label={p.running ? "Send guidance" : "Run"}
        >
          <ArrowUp strokeWidth={2} />
        </Button>
      </div>

      <CaptureRow {...p.capture} live={p.live} ready={p.ready} />

      {(p.live || (p.allowLive && !p.running)) && (
        <div className="flex items-center gap-3 px-1">
          <Button size="sm" variant={p.live ? "danger" : "glass"} disabled={p.switching} onClick={p.onLive}>
            {p.live ? "Stop live voice" : "Start live voice"}
          </Button>
          <span className="text-xs text-muted-foreground" aria-live="polite">
            {p.live ? (p.settings.continuous_live ? "Continuous · mic + screen · close to stop" : "Mic + screen · close panel to stop") : "Shares mic + screen with OpenAI · API charges apply"}
          </span>
        </div>
      )}

      {(p.previous || p.narration || (p.running && p.detail) || p.error) && (
      <div className="flex flex-col gap-1.5 px-3 pb-1" aria-live="polite">
        {p.previous && <p className="line-clamp-1 text-[13px] text-white/25 transition-opacity">{p.previous}</p>}
        {p.narration && <p className="whitespace-pre-wrap break-words text-[14px] leading-5 text-white/90 select-text">{p.narration}</p>}
        {p.running && p.detail && (
          <p className="flex items-center gap-1.5 truncate text-xs text-muted-foreground">
            <Loader2 className="size-3 animate-spin" strokeWidth={1.5} />
            <span className="truncate">{p.detail}</span>
          </p>
        )}
        {p.timing && <p className="text-[11px] tabular-nums text-muted-foreground">{p.timing}</p>}
        {p.error && <p className="whitespace-pre-wrap break-words text-xs text-destructive/80 select-text">{p.error}</p>}
      </div>
      )}
      <Companion settings={p.settings} busy={p.running || p.live} onSave={p.saveTools} onReset={p.resetDisplay} />
    </div>
  );
}
