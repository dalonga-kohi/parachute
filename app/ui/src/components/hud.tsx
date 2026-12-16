import { useEffect, useRef, useState, type PointerEvent, type RefObject } from "react";
import { ArrowUp, Loader2, Mic, Square } from "lucide-react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/input";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { Blob, type BlobState } from "./blob";
import { startWindowDrag } from "@/lib/window-drag";
import { cn } from "@/lib/utils";

export type HudKind = "you" | "bot" | "detail" | "error";
export interface HudMessage { kind: HudKind; text: string; live?: boolean }

interface Props {
  layout: "orb" | "hud";
  onLayout: (layout: "orb" | "hud") => void;
  blob: BlobState;
  level: RefObject<number[]>;
  pulse: number;
  message: HudMessage | null;
  /** Something is happening (a task, speech, a reply being spoken): keep the prompt up. */
  active: boolean;
  running: boolean;
  listening: boolean;
  canListen: boolean;
  onOpen: () => void;
  onMic: () => void;
  onStop: () => void;
  onSubmit: (text: string) => void;
}

/** How long the prompt stays after things go quiet (longer for long replies), and after the pointer leaves. */
const QUIET_MS = 6000;
const QUIET_PER_CHAR_MS = 50;
const QUIET_MAX_MS = 45000;
const HOVER_MS = 1200;
/** Matches the prompt's fade-out, so the window shrinks only once the prompt is gone. */
const FADE_MS = 350;

/** The minimal HUD: the blob, and under it a prompt that shows one message at a time. */
export function Hud(p: Props) {
  const [text, setText] = useState("");
  const [focused, setFocused] = useState(false);
  const [hovered, setHovered] = useState(false);
  const [quiet, setQuiet] = useState(false);
  const [calm, setCalm] = useState(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const hoverTimer = useRef(0);

  // Go quiet a while after the last activity or message.
  useEffect(() => {
    setQuiet(false);
    if (p.active) return;
    const length = p.message?.text.length ?? 0;
    const id = window.setTimeout(() => setQuiet(true), Math.min(QUIET_MAX_MS, QUIET_MS + length * QUIET_PER_CHAR_MS));
    return () => clearTimeout(id);
  }, [p.active, p.message?.text, p.message?.kind]);

  // An error turns the blob warm for a moment, not until the next task.
  useEffect(() => {
    setCalm(false);
    if (p.blob !== "error") return;
    const id = window.setTimeout(() => setCalm(true), 5000);
    return () => clearTimeout(id);
  }, [p.blob]);

  const show = !!text || focused || hovered || p.active || (!!p.message?.text && !quiet);
  const { layout, onLayout } = p;
  useEffect(() => {
    if (show && layout === "orb") onLayout("hud");
    if (!show && layout === "hud") {
      const id = window.setTimeout(() => onLayout("orb"), FADE_MS);
      return () => clearTimeout(id);
    }
  }, [show, layout, onLayout]);

  // Auto-grow up to 3 lines.
  useEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = "0px";
    el.style.height = Math.min(el.scrollHeight, 72) + "px";
  }, [text]);

  const submit = () => {
    const t = text.trim();
    if (!t) return;
    p.onSubmit(t);
    setText("");
  };

  // A click on the blob opens the full panel; pressing and moving drags the HUD.
  const press = useRef<{ x: number; y: number } | null>(null);
  const blobDown = (e: PointerEvent) => {
    if (e.button !== 0) return;
    press.current = { x: e.clientX, y: e.clientY };
  };
  const blobMove = (e: PointerEvent) => {
    const start = press.current;
    if (!start || Math.hypot(e.clientX - start.x, e.clientY - start.y) < 4) return;
    press.current = null;
    getCurrentWindow().startDragging().catch(() => {});
  };
  const blobUp = () => {
    if (press.current) p.onOpen();
    press.current = null;
  };

  const message = !text && p.message?.text ? p.message : null;
  const visible = show && layout === "hud";
  const stop = p.running && !text.trim();

  return (
    <div
      className="flex h-full w-full flex-col items-center pt-2"
      onPointerDown={startWindowDrag}
      onPointerEnter={() => { clearTimeout(hoverTimer.current); setHovered(true); }}
      onPointerLeave={() => { hoverTimer.current = window.setTimeout(() => setHovered(false), HOVER_MS); }}
    >
      <Tooltip>
        <TooltipTrigger asChild>
          <div
            data-no-drag
            role="button"
            tabIndex={0}
            aria-label="Open Parachute"
            className="size-[104px] shrink-0 cursor-pointer outline-none transition-transform duration-300 active:scale-95"
            onPointerDown={blobDown}
            onPointerMove={blobMove}
            onPointerUp={blobUp}
            onPointerCancel={() => { press.current = null; }}
            onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); p.onOpen(); } }}
          >
            <Blob
              state={p.blob === "error" && calm ? "idle" : p.blob}
              level={p.level}
              pulse={p.pulse}
              className={cn("size-full", p.blob === "error" && !calm && "animate-shake")}
            />
          </div>
        </TooltipTrigger>
        <TooltipContent side="bottom">Open Parachute · drag to move</TooltipContent>
      </Tooltip>

      <div
        className={cn(
          "hud-prompt mt-0.5 flex w-[440px] cursor-text items-end gap-2 rounded-[24px] py-2 pl-[18px] pr-2",
          "transition-[opacity,transform,background-color] duration-350 ease-[cubic-bezier(.2,.8,.2,1)]",
          visible ? "translate-y-0 scale-100 opacity-100" : "pointer-events-none -translate-y-1.5 scale-[0.97] opacity-0",
        )}
        aria-hidden={!visible}
        onClick={() => input.current?.focus()}
      >
        <div className="grid min-w-0 flex-1 py-1.5 [&>*]:[grid-area:1/1]">
          <Textarea
            ref={input}
            rows={1}
            value={text}
            tabIndex={visible ? 0 : -1}
            placeholder={message ? "" : p.running ? "Add guidance…" : "Ask Parachute…"}
            onChange={(e) => setText(e.target.value)}
            onFocus={() => setFocused(true)}
            onBlur={() => setFocused(false)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                submit();
              } else if (e.key === "Escape") {
                e.preventDefault();
                setText("");
                input.current?.blur();
              }
            }}
            aria-label="Task"
          />
          {message && (
            <p
              key={message.kind}
              aria-live="polite"
              className={cn(
                // The whole reply, scrollable; never cut short.
                "hud-line max-h-[192px] overflow-y-auto whitespace-pre-wrap break-words pr-1 text-[15px] leading-6",
                message.kind === "you" && "text-white/60",
                message.kind === "bot" && "text-white/90",
                message.kind === "detail" && "flex items-center gap-1.5 text-[13px] text-muted-foreground",
                message.kind === "error" && "text-[13px] text-destructive/85",
              )}
            >
              {message.kind === "detail" && <Loader2 className="size-3 shrink-0 animate-spin" strokeWidth={1.5} />}
              <span className={cn(message.kind === "detail" && "truncate")}>{message.text}</span>
              {message.live && <span className="hud-caret" />}
            </p>
          )}
        </div>

        <Button
          variant="ghost"
          size="icon-sm"
          tabIndex={visible ? 0 : -1}
          onClick={(e) => { e.stopPropagation(); p.onMic(); }}
          disabled={!p.canListen}
          aria-pressed={p.listening}
          aria-label={p.listening ? "Stop listening" : "Talk"}
          className={cn(p.listening && "bg-white/12 text-accent hover:bg-white/16 hover:text-accent")}
        >
          <Mic strokeWidth={1.75} />
        </Button>
        <Button
          variant="primary"
          size="icon-sm"
          tabIndex={visible ? 0 : -1}
          onClick={(e) => { e.stopPropagation(); if (stop) p.onStop(); else submit(); }}
          disabled={!stop && !text.trim()}
          aria-label={stop ? "Stop" : p.running ? "Send guidance" : "Run"}
        >
          {stop ? <Square strokeWidth={1.5} className="fill-current" /> : <ArrowUp strokeWidth={2} />}
        </Button>
      </div>
    </div>
  );
}
