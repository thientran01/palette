# Edge snap lands flush, no margin

**Date:** 2026-12-02
**Builds on:** `2026-07-21-edge-snap-no-corner-magnet.md` (the rule is unchanged: per-axis snap within `RAIL_PX`, otherwise the drop stands).

## The complaint

Thien, with a screenshot of the pill in the bottom-left corner over a fullscreen game:

> when it gets to a corner we have a bit of margin that snaps the player to that space? can we remove that but keep the margin snap to be the very edge

The pill sat 12px off the left and bottom edges, which "looks weird" over a game.

## The change

- `MARGIN_LOGICAL` (12px inset) is gone. The snap lines are the screen edges themselves.
- Placement runs on the footprint (the `MODE_SIZES` box), which has a 6px transparent
  gutter around the visible shell (App.tsx `SHELL_SEAT`, `left-1.5` etc). A margin of 0
  would still leave the shell 6px off the edge, so the footprint lines sit
  `GUTTER_LOGICAL` (6px) **past** the edge, and the footprint and window clamps allow
  exactly that gutter to hang off-screen. The visible shell, border included, touches
  the edge. Its drop shadow is clipped on that side.
- Both rects still contribute lines, so the bottom keeps two: flush on top of the
  taskbar (work area) and flush with the true screen bottom (monitor). Over a
  fullscreen game the taskbar is gone and the monitor line is the one in reach.
- Reset position and the first-launch seat (bottom-right of the work area) are flush too.

`RAIL_PX` stays 24, so a drop has to come within 24px of where the shell would sit
flush, the same feel as before, just measured to the new line.
