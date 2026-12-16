import { useEffect, useState, type RefObject } from "react";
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

function Waveform({ levels }: Pick<CaptureProps, "levels">) {
  const [bars, setBars] = useState<number[]>([]);
  useEffect(() => {
    const timer = window.setInterval(() => setBars([...levels.current]), 50);
    return () => clearInterval(timer);
  }, [levels]);
  return (
    <span aria-hidden className="flex h-5 items-center gap-[2px] motion-reduce:hidden">
      {bars.map((rms, i) => (
        <span key={i} className="w-[3px] rounded-full bg-current transition-[height] duration-75"
          style={{ height: 3 + 17 * Math.min(1, Math.sqrt(rms * 5)) }} />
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
    window.addEventListener("focus", refresh);
    window.addEventListener("resize", refresh);
    return () => {
      current = false;
      window.removeEventListener("focus", refresh);
      window.removeEventListener("resize", refresh);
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
