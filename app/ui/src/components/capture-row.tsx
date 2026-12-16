import { useEffect, useRef, useState, type RefObject } from "react";
import { Loader2, Mic, Monitor } from "lucide-react";
import { api, errText, type ScreenInfo } from "@/lib/api";
import { Select, SelectContent, SelectItem, SelectTrigger } from "./ui/select";

export interface CaptureProps {
  monitor: number;
  onMonitor: (index: number) => Promise<void>;
  locked: boolean;
  localMic: boolean;
  wake: boolean;
  awake: boolean;
  speaking: boolean;
  levels: RefObject<number[]>;
}

const BARS = 16;

// Animates bar heights directly, without a React render per audio packet.
function Waveform({ levels }: Pick<CaptureProps, "levels">) {
  const root = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    let frame = 0;
    const draw = () => {
      const bars = root.current?.children;
      if (bars) {
        const values = levels.current;
        for (let i = 0; i < bars.length; i++) {
          const rms = values[i] ?? 0;
          (bars[i] as HTMLElement).style.height = `${3 + 17 * Math.min(1, Math.sqrt(rms * 5))}px`;
        }
      }
      frame = requestAnimationFrame(draw);
    };
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, [levels]);
  return (
    <span ref={root} aria-hidden className="flex h-5 items-center gap-[2px] motion-reduce:hidden">
      {Array.from({ length: BARS }, (_, i) => (
        <span key={i} className="h-[3px] w-[3px] rounded-full bg-current transition-[height] duration-75" />
      ))}
    </span>
  );
}

export function CaptureRow(p: CaptureProps & { live: boolean; ready: boolean }) {
  const [screens, setScreens] = useState<ScreenInfo[]>([]);
  const [error, setError] = useState("");
  useEffect(() => {
    let current = true;
    const refresh = () => api.listMonitors().then((items) => {
      if (current) { setScreens(items); setError(""); }
    }).catch((e) => { if (current) setError(errText(e)); });
    refresh();
    // Displays change rarely; refreshing on focus is enough. Resizing the window
    // (every panel or settings switch) must not re-enumerate the GPU outputs.
    window.addEventListener("focus", refresh);
    return () => {
      current = false;
      window.removeEventListener("focus", refresh);
    };
  }, []);
  const available = screens.some(s => s.index === p.monitor);
  return (
    <div className="flex items-center justify-between gap-1 px-2 text-xs">
      <span role="status" className="flex items-center gap-2 text-accent">
        {p.ready ? <><Waveform levels={p.levels} />{p.speaking ? "Live · Speaking" : "Live · Listening"}</>
          : p.live ? <><Loader2 className="size-4 animate-spin" />Connecting…</>
          : p.speaking ? "Speaking…"
          : p.localMic ? <><Mic className="size-4" />{p.wake ? p.awake ? "Listening for follow-ups" : "Say “Hey Parachute”" : "Windows · Listening"}</>
          : <span className="text-muted-foreground">Microphone off</span>}
      </span>
      <Select value={String(p.monitor)} disabled={p.locked || !screens.length || !!error}
        onValueChange={value => void p.onMonitor(Number(value))}>
        <SelectTrigger aria-label="Capture screen" title={error || "Capture screen"}
          className="h-8 w-auto gap-1.5 border-transparent bg-transparent px-2 text-xs text-white/80">
          <Monitor className="size-4" />
          {available && !error ? `Screen ${p.monitor + 1}` : "Unavailable"}
        </SelectTrigger>
        <SelectContent align="end" className="bg-neutral-900">
          {screens.map(s => (
            <SelectItem key={s.index} value={String(s.index)}>
              Screen {s.index + 1} · {s.rect.w} × {s.rect.h}{s.primary && " · Primary"}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}
