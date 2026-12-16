import { useEffect, useId, useRef, type RefObject } from "react";
import { cn } from "@/lib/utils";

export type BlobState = "idle" | "listening" | "thinking" | "acting" | "speaking" | "error";

type Lch = [number, number, number];
interface Palette { hi: Lch; mid: Lch; lo: Lch; a: Lch; b: Lch }

// Pale periwinkle → vivid blue → indigo, lit by cyan and violet. Errors warm it.
const BLUE: Palette = { hi: [0.9, 0.06, 245], mid: [0.66, 0.16, 256], lo: [0.44, 0.17, 268], a: [0.86, 0.12, 212], b: [0.72, 0.16, 292] };
const WARM: Palette = { hi: [0.88, 0.07, 25], mid: [0.68, 0.17, 22], lo: [0.46, 0.15, 12], a: [0.86, 0.1, 50], b: [0.7, 0.16, 0] };

const TEMPO: Record<BlobState, number> = { idle: 0.5, listening: 1.3, thinking: 1, acting: 2, speaking: 1.5, error: 0.6 };
const SPIN: Record<BlobState, number> = { idle: 0.15, listening: 0.5, thinking: 2.2, acting: 4.5, speaking: 0.8, error: 0.2 };
const LIGHT_A: Record<BlobState, number> = { idle: 0.45, listening: 0.95, thinking: 0.55, acting: 0.95, speaking: 0.85, error: 0.7 };
const LIGHT_B: Record<BlobState, number> = { idle: 0.4, listening: 0.55, thinking: 0.95, acting: 0.5, speaking: 0.8, error: 0.6 };

const N = 9;
const ok = ([l, c, h]: Lch, a = 1) => `oklch(${l.toFixed(3)} ${c.toFixed(3)} ${h.toFixed(1)} / ${a.toFixed(3)})`;
// Hue takes the short way round (blue → red via violet, not via green).
const mix = (x: Lch, y: Lch, k: number): Lch => {
  const dh = ((y[2] - x[2] + 540) % 360) - 180;
  return [x[0] + (y[0] - x[0]) * k, x[1] + (y[1] - x[1]) * k, (x[2] + dh * k + 360) % 360];
};

/** A smooth closed curve through N points whose radii are sums of slow sines. */
function blobPath(t: number, r: number, amp: number, wobble: number) {
  const pts: [number, number][] = [];
  for (let i = 0; i < N; i++) {
    const a = (i / N) * Math.PI * 2;
    const n = Math.sin(t * 0.9 + i * 1.7) * 0.55 + Math.sin(t * 1.6 * wobble - i * 2.3) * 0.45;
    pts.push([Math.cos(a) * (r + n * amp), Math.sin(a) * (r + n * amp)]);
  }
  const f = (v: number) => v.toFixed(2);
  let d = `M${f(pts[0][0])} ${f(pts[0][1])}`;
  for (let i = 0; i < N; i++) {
    const p0 = pts[(i - 1 + N) % N], p1 = pts[i], p2 = pts[(i + 1) % N], p3 = pts[(i + 2) % N];
    d += `C${f(p1[0] + (p2[0] - p0[0]) / 6)} ${f(p1[1] + (p2[1] - p0[1]) / 6)} ${f(p2[0] - (p3[0] - p1[0]) / 6)} ${f(p2[1] - (p3[1] - p1[1]) / 6)} ${f(p2[0])} ${f(p2[1])}`;
  }
  return d + "Z";
}

interface Props {
  state: BlobState;
  /** Live microphone level (0..1), when one is available. */
  level?: RefObject<number[]>;
  /** Changes each time speech is recognized; every change gives the blob a kick. */
  pulse?: number;
  className?: string;
}

/**
 * Parachute's face: an abstract blue blob that changes shape with what the app is doing.
 * Animated straight on the SVG each frame (no React render per frame).
 */
export function Blob({ state, level, pulse = 0, className }: Props) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const svg = useRef<SVGSVGElement>(null);
  const live = useRef({ state, level, kick: 0 });
  live.current.state = state;
  live.current.level = level;

  useEffect(() => { live.current.kick = 0.55; }, [pulse]);

  useEffect(() => {
    const root = svg.current;
    if (!root) return;
    const q = (id: string) => root.querySelector(`[data-p="${id}"]`) as SVGElement;
    const [shape, rim, halo, clip, l1, l2, l3, depth, s0, s1, s2] =
      ["shape", "rim", "halo", "clip", "l1", "l2", "l3", "depth", "s0", "s1", "s2"].map(q);
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    const pal = { ...BLUE };
    let energy = 0, angle = 0, T = 0, active = 0, la = LIGHT_A.idle, lb = LIGHT_B.idle;
    let last = performance.now(), frame = 0, drawn = 0;

    const draw = (now: number) => {
      frame = requestAnimationFrame(draw);
      const s = live.current.state;
      // Idle needs no more than ~30 fps.
      if (s === "idle" && now - drawn < 32) return;
      drawn = now;
      const dt = Math.min(0.05, (now - last) / 1000);
      last = now;
      const t = now / 1000;
      const calmMotion = reduced.matches ? 0.25 : 1;

      const levels = live.current.level?.current;
      const mic = levels?.length ? Math.min(1, Math.sqrt((levels[levels.length - 1] ?? 0) * 5)) : 0;
      live.current.kick *= Math.exp(-dt * 3);
      let target = 0.05;
      if (s === "listening") target = 0.22 + 0.08 * Math.sin(t * 2.3) + Math.max(mic * 0.7, live.current.kick);
      else if (s === "speaking") target = 0.3 + 0.55 * Math.abs(Math.sin(t * 6.3)) * (0.6 + 0.4 * Math.sin(t * 1.3));
      else if (s === "thinking") target = 0.18;
      else if (s === "acting") target = 0.25;
      else if (s === "error") target = 0.12;
      energy += (Math.min(1, target) - energy) * Math.min(1, dt * 10);
      T += dt * TEMPO[s] * calmMotion;
      angle += dt * SPIN[s] * calmMotion;

      const k = Math.min(1, dt * 4);
      const want = s === "error" ? WARM : BLUE;
      for (const key of ["hi", "mid", "lo", "a", "b"] as const) pal[key] = mix(pal[key], want[key], k);
      active += ((s === "idle" ? 0 : 1) - active) * k;
      la += (LIGHT_A[s] - la) * k;
      lb += (LIGHT_B[s] - lb) * k;

      // Idle is a touch quieter: slightly less light and chroma.
      const calm = (c: Lch): Lch => [c[0] - 0.04 * (1 - active), c[1] * (0.8 + 0.2 * active), c[2]];
      s0.setAttribute("stop-color", ok(calm(pal.hi)));
      s1.setAttribute("stop-color", ok(calm(pal.mid)));
      s2.setAttribute("stop-color", ok(calm(pal.lo)));

      const r = 32 + energy * 5 + Math.sin(t * 1.2) * 0.6 * calmMotion;
      const d = blobPath(T, r, (1.4 + energy * 5.5) * calmMotion, 1 + energy);
      shape.setAttribute("d", d);
      rim.setAttribute("d", d);
      clip.setAttribute("d", d);
      halo.setAttribute("d", blobPath(T + 0.4, r - 1, (2 + energy * 6) * calmMotion, 1));
      halo.setAttribute("fill", ok(pal.mid, 0.28 + 0.4 * active * (0.5 + energy)));
      rim.setAttribute("stroke", ok([0.97, 0.03, 240], 0.18 + 0.12 * active));

      const orbit = (m: number, rad: number, ph: number) => [Math.cos(angle * m + ph) * rad, Math.sin(angle * m * 1.13 + ph) * rad];
      const [x1, y1] = orbit(1, 11 + energy * 6, 0), [x2, y2] = orbit(-1.4, 13, 2.1), [x3, y3] = orbit(0.8, 8, 4.2);
      l1.setAttribute("cx", String(x1)); l1.setAttribute("cy", String(y1)); l1.setAttribute("r", String(13 + energy * 9));
      l2.setAttribute("cx", String(x2)); l2.setAttribute("cy", String(y2)); l2.setAttribute("r", String(12 + energy * 6));
      l3.setAttribute("cx", String(x3)); l3.setAttribute("cy", String(y3));
      l1.setAttribute("fill", ok(pal.a, la));
      l2.setAttribute("fill", ok(pal.b, lb));
      l3.setAttribute("opacity", String(0.12 + 0.35 * active * energy));
      depth.setAttribute("cx", String(14 + Math.sin(T * 0.7) * 2));
      depth.setAttribute("cy", String(18 + Math.cos(T * 0.6) * 2));
      depth.setAttribute("fill", ok(pal.lo, 0.55));
    };
    frame = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(frame);
  }, []);

  const id = (name: string) => `${name}-${uid}`;
  return (
    <svg ref={svg} viewBox="-50 -50 100 100" aria-hidden className={cn("overflow-visible", className)}>
      <defs>
        <filter id={id("soft")} x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur stdDeviation="6" /></filter>
        <filter id={id("glow")} x="-80%" y="-80%" width="260%" height="260%"><feGaussianBlur stdDeviation="8" /></filter>
        <filter id={id("spec")} x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="2.2" /></filter>
        <radialGradient id={id("body")} cx="36%" cy="28%" r="78%">
          <stop data-p="s0" offset="0" />
          <stop data-p="s1" offset=".55" />
          <stop data-p="s2" offset="1" />
        </radialGradient>
        <clipPath id={id("clip")}><path data-p="clip" /></clipPath>
      </defs>
      <path data-p="halo" filter={`url(#${id("glow")})`} />
      <path data-p="shape" fill={`url(#${id("body")})`} />
      <g clipPath={`url(#${id("clip")})`}>
        <circle data-p="depth" r="22" filter={`url(#${id("soft")})`} />
        <circle data-p="l1" r="16" filter={`url(#${id("soft")})`} style={{ mixBlendMode: "screen" }} />
        <circle data-p="l2" r="12" filter={`url(#${id("soft")})`} style={{ mixBlendMode: "screen" }} />
        <circle data-p="l3" r="8" fill="white" filter={`url(#${id("soft")})`} style={{ mixBlendMode: "screen" }} />
        <ellipse cx="-11" cy="-17" rx="11" ry="6" fill="white" opacity=".38" transform="rotate(-28 -11 -17)" filter={`url(#${id("spec")})`} />
      </g>
      <path data-p="rim" fill="none" strokeWidth=".8" />
    </svg>
  );
}
