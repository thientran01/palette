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
 * turns into background positions. Layout offsets, not getBoundingClientRect:
 * a seat caught mid-slide must not bake its transform in.
 */
export function layoutOffset(el: HTMLElement): { x: number; y: number } {
  let x = 0;
  let y = 0;
  for (let n: HTMLElement | null = el; n; n = n.offsetParent as HTMLElement | null) {
    x += n.offsetLeft;
    y += n.offsetTop;
  }
  return { x, y };
}

export function alignToWindow(el: HTMLElement): () => void {
  const place = () => {
    const { x, y } = layoutOffset(el);
    el.style.setProperty("--px", `${x}px`);
    el.style.setProperty("--py", `${y}px`);
    el.style.setProperty("--pb", `${window.innerHeight - y - el.offsetHeight}px`);
  };
  // The plane is overflow-hidden and places its lines with transforms, so
  // it never scrolls on purpose. The browser can still scroll it (a click or
  // focus bringing a line into view), and then the copies inside it ride up
  // and leave a bare box under the lyrics. Put it straight back.
  const unscroll = () => {
    if (el.scrollTop || el.scrollLeft) el.scrollTo(0, 0);
  };
  el.addEventListener("scroll", unscroll);
  place();
  const ro = new ResizeObserver(place);
  ro.observe(el);
  window.addEventListener("resize", place);
  return () => {
    ro.disconnect();
    el.removeEventListener("scroll", unscroll);
    window.removeEventListener("resize", place);
  };
}
