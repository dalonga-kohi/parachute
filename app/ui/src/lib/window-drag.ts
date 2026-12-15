import type { PointerEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

/** Things that keep their own pointer behaviour instead of moving the window. */
const INTERACTIVE =
  "button, a, input, textarea, select, label, [role='slider'], [role='switch'], [role='combobox'], [role='listbox'], [role='option'], [data-no-drag]";

/** Is the pointer on the element's own scrollbar (not its content)? */
function onScrollbar(e: PointerEvent, el: Element): boolean {
  const r = el.getBoundingClientRect();
  return (
    (el.scrollHeight > el.clientHeight && e.clientX >= r.left + el.clientWidth) ||
    (el.scrollWidth > el.clientWidth && e.clientY >= r.top + el.clientHeight)
  );
}

/**
 * Pointer-down handler that drags the whole window from any non-interactive spot.
 * The backend remembers where the rail was dropped and keeps it there.
 */
export function startWindowDrag(e: PointerEvent) {
  if (e.button !== 0 || e.pointerType === "touch") return;
  const target = e.target as Element | null;
  if (!target || target.closest(INTERACTIVE) || onScrollbar(e, target)) return;
  e.preventDefault();
  getCurrentWindow()
    .startDragging()
    .catch(() => {});
}
