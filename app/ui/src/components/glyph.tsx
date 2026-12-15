/** Parachute mark: a canopy arc with three lines meeting at a point. Original glyph. */
export function Glyph({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={1.6} strokeLinecap="round" strokeLinejoin="round" className={className} aria-hidden>
      <path d="M3 11a9 9 0 0 1 18 0" />
      <path d="M3 11c1.5-1.2 3-1.2 4.5 0c1.5-1.2 3-1.2 4.5 0c1.5-1.2 3-1.2 4.5 0c1.5-1.2 3-1.2 4.5 0" />
      <path d="M3 11l9 8.5L21 11" />
      <path d="M12 11v8.5" />
    </svg>
  );
}
