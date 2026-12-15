import { cn } from "@/lib/utils";

export type Activity = "idle" | "thinking" | "acting" | "error" | "listening";

/** A circular ring that communicates state through motion, not numbers. */
export function StatusRing({ activity, className }: { activity: Activity; className?: string }) {
  const color =
    activity === "error" ? "stroke-destructive" : activity === "acting" ? "stroke-accent" : "stroke-white";
  const spinning = activity === "thinking" || activity === "acting";
  return (
    <div className={cn("relative size-9", className)} role="status" aria-label={activity}>
      <svg viewBox="0 0 36 36" className="absolute inset-0">
        <circle cx="18" cy="18" r="14" className="fill-none stroke-white/12" strokeWidth="3" />
      </svg>
      <svg
        viewBox="0 0 36 36"
        className={cn(
          "absolute inset-0 transition-opacity duration-500",
          activity === "idle" ? "opacity-0" : "opacity-100",
          activity === "thinking" && "animate-spin-slow",
          activity === "acting" && "animate-spin-fast",
        )}
      >
        <circle
          cx="18"
          cy="18"
          r="14"
          className={cn("fill-none transition-[stroke] duration-300", color)}
          strokeWidth="3"
          strokeLinecap="round"
          strokeDasharray={spinning ? "22 66" : "88 0"}
          transform="rotate(-90 18 18)"
        />
      </svg>
      <span
        className={cn(
          "absolute left-1/2 top-1/2 size-1.5 -translate-x-1/2 -translate-y-1/2 rounded-full transition-colors",
          activity === "idle" ? "bg-white/40" : activity === "error" ? "bg-destructive" : "bg-white",
        )}
      />
    </div>
  );
}
