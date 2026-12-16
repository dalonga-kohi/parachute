import { Mic, Settings2, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { Glyph } from "./glyph";
import { Blob, type BlobState } from "./blob";
import { StatusRing, type Activity } from "./status-ring";
import { cn } from "@/lib/utils";
import type { Dock } from "@/lib/api";

interface RailProps {
  activity: Activity;
  running: boolean;
  listening: boolean;
  canListen: boolean;
  onGlyph: () => void;
  /** With the minimal HUD on: the blob's state. The top button then shows the blob and collapses to the HUD. */
  hud: BlobState | null;
  onMic: () => void;
  onStop: () => void;
  onSettings: () => void;
  settingsOpen: boolean;
  dock: Dock;
}

function Tip({ label, dock, children }: { label: string; dock: Dock; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      {/* Toward the screen centre, away from the edge the rail sits on. */}
      <TooltipContent side={dock === "left" ? "right" : "left"}>{label}</TooltipContent>
    </Tooltip>
  );
}

/** The black rail: pill body plus a detached circle for settings. */
export function Rail(p: RailProps) {
  return (
    <div className="flex h-full shrink-0 flex-col items-center gap-2">
      <div className="drag relative flex w-14 flex-1 flex-col items-center gap-3 rounded-full bg-rail py-3 shadow-[0_20px_50px_-15px_rgba(0,0,0,0.7)]">
        {p.hud ? (
          <Tip dock={p.dock} label="Back to HUD · Esc">
            <Button variant="rail" size="icon" onClick={p.onGlyph} aria-label="Back to HUD" className="size-10 p-0 hover:bg-transparent [&_svg]:size-10">
              <Blob state={p.hud} className="transition-transform duration-200 hover:scale-110" />
            </Button>
          </Tip>
        ) : (
          <Tip dock={p.dock} label="Parachute">
            <Button variant="rail" size="icon" onClick={p.onGlyph} aria-label="Open Parachute" className="size-10 [&_svg]:size-6">
              <Glyph />
            </Button>
          </Tip>
        )}

        <div className="h-px w-6 bg-white/10" />

        <Tip dock={p.dock} label={p.listening ? "Stop listening" : "Talk"}>
          <Button
            variant="rail"
            size="icon"
            onClick={p.onMic}
            disabled={!p.canListen}
            aria-pressed={p.listening}
            aria-label="Voice"
            className={cn("relative", p.listening && "bg-white text-black hover:bg-white/90 hover:text-black")}
          >
            {p.listening && <span className="absolute inset-0 rounded-full ring-2 ring-white/60 animate-breathe" />}
            <Mic strokeWidth={1.5} />
          </Button>
        </Tip>

        <StatusRing activity={p.activity} />

        <div
          className={cn(
            "grid transition-all duration-300",
            p.running ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0",
          )}
        >
          <div className="overflow-hidden">
            <Tip dock={p.dock} label="Stop">
              <Button variant="rail" size="icon" onClick={p.onStop} aria-label="Stop" tabIndex={p.running ? 0 : -1}>
                <Square strokeWidth={1.5} className="fill-current" />
              </Button>
            </Tip>
          </div>
        </div>
      </div>

      <Tip dock={p.dock} label="Settings">
        <Button
          variant="rail"
          size="icon"
          onClick={p.onSettings}
          aria-label="Settings"
          aria-pressed={p.settingsOpen}
          className={cn(
            "size-12 shadow-[0_12px_30px_-10px_rgba(0,0,0,0.7)] [&_svg]:size-5",
            p.settingsOpen && "bg-white text-black hover:bg-white/90 hover:text-black",
          )}
        >
          <Settings2 strokeWidth={1.5} />
        </Button>
      </Tip>
    </div>
  );
}
