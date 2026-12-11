/*
 * Line a window-sized background up with the window from inside an element
 * that can't use background-attachment: fixed.
 *
 * Focus mode's soundfield (Soundfield.tsx) is one image behind the room.
 * The lyric column's text plane is opaque (so its lines keep ClearType,
 * index.css .text-plane), so it has to paint the same image itself. Its
 * translateZ(0) makes `fixed` attach to the plane instead of the window, so
 * this publishes where the plane sits instead: --px / --py (its left and top
 * in the window) and --pb (window bottom minus its bottom), which index.css
 * turns into background positions.
 *
 * Where it sits is where it's drawn (getBoundingClientRect), and while the
 * room's seat slides on a song change that moves every frame. A layout-only
 * position left the plane's copy riding 20px off the room's for the whole
 * slide, and with the seat fading the plane read as a dark box behind the
 * lyrics on every skip (Thien, 2026-12-11). So the plane follows itself
 * frame by frame for a moment after it mounts and again when its seat
 * starts to leave (`follow`); the rest of the time it sits still and only a
 * resize moves it.
 */
export interface WindowAlign {
  /** Re-place every frame for `ms`: the seat around this plane is moving. */
  follow(ms: number): void;
  stop(): void;
}

export function alignToWindow(el: HTMLElement): WindowAlign {
  let lastX = NaN;
  let lastY = NaN;
  let lastB = NaN;
  const place = () => {
    const r = el.getBoundingClientRect();
    const b = window.innerHeight - r.bottom;
    if (r.left === lastX && r.top === lastY && b === lastB) return;
    lastX = r.left;
    lastY = r.top;
    lastB = b;
    el.style.setProperty("--px", `${r.left}px`);
    el.style.setProperty("--py", `${r.top}px`);
    el.style.setProperty("--pb", `${b}px`);
  };
  // The plane is overflow-hidden and places its lines with transforms, so
  // it never scrolls on purpose. The browser can still scroll it (a click or
  // focus bringing a line into view), and then the copies inside it ride up
  // and leave a bare box under the lyrics. Put it straight back.
  const unscroll = () => {
    if (el.scrollTop || el.scrollLeft) el.scrollTo(0, 0);
  };
  let frame = 0;
  let until = 0;
  const tick = () => {
    place();
    frame = performance.now() < until ? requestAnimationFrame(tick) : 0;
  };
  const follow = (ms: number) => {
    until = Math.max(until, performance.now() + ms);
    if (!frame) frame = requestAnimationFrame(tick);
  };
  el.addEventListener("scroll", unscroll);
  place();
  const ro = new ResizeObserver(place);
  ro.observe(el);
  window.addEventListener("resize", place);
  return {
    follow,
    stop() {
      cancelAnimationFrame(frame);
      frame = 0;
      ro.disconnect();
      el.removeEventListener("scroll", unscroll);
      window.removeEventListener("resize", place);
    },
  };
}
