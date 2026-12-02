# No edge snap: only keep the widget on screen

**Date:** 2026-12-02
**Supersedes:** the edge-line half of `2026-07-21-edge-snap-no-corner-magnet.md` (the footprint-space settle and persisted corner stay).

## The complaint

Thien, with a screenshot of the pill in the bottom-left corner over a fullscreen game:

> when it gets to a corner we have a bit of margin that snaps the player to that space? can we remove that but keep the margin snap to be the very edge

A first pass kept the 24px near-edge snap and made it land flush instead of 12px in. Live on that build:

> It should only snap to the edge if you drag the player off the screen. right now if youre a bit close it snaps. i only want to prevent the player from being off screen

## The rule

On drag release the widget stays exactly where it was dropped. The only correction is the clamp:
if any part of the visible shell is off the monitor, it is pulled back until the shell sits flush on
that edge. Each axis is clamped on its own, so dragging off the left edge fixes X and leaves Y alone.

- `RAIL_PX`, `snap_axis` and `MARGIN_LOGICAL` are gone.
- The clamp rect is the full monitor, not the work area, so the widget may sit over the taskbar, and over
  a fullscreen game it can sit flush with the true screen bottom.
- Placement measures the footprint (the `MODE_SIZES` box), which has a 6px transparent gutter around the
  visible shell (App.tsx `SHELL_SEAT`, `left-1.5` etc). The clamp, the window clamp in `window_origin` and
  `corner_origin` all let exactly that gutter (`GUTTER_LOGICAL`) hang past the edge, so "flush" means the
  shell's border touches the edge. Its drop shadow is clipped on that side.
- Reset position and the first-launch seat (bottom-right of the work area) are flush too.
