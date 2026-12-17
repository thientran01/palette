import type { NowPlaying } from "../types";

export interface LyricWord {
  t: number;
  text: string;
  end?: number;
  /** Acoustic spelling checkpoints within the original word span. */
  points?: { t: number; fraction: number }[];
  /** Source-timed vocal phrase, not an acoustically measured word. */
  timing?: "phrase";
  /** Stamp of the LRC line this word belongs to (align.rs). Attachment
   * keys on this when present — a word placed before its own stamp must
   * not land on the previous row. */
  line_t?: number;
  /** The review's support for the word's onset, 0-1 to two decimals
   * (acoustic.rs, sync_review.rs). Absent on unchecked words. */
  support?: number;
  /** Timed by the listener's hand (karaoke/fixes.rs, lib/lineFix.ts):
   * tapped in, or one word holding the line to light it whole. */
  fixed?: "timed" | "plain";
  /** Echora only (echora.rs): sung on its backing stream, over the
   * lead, with its own timing. */
  backing?: boolean;
  /** Timed by Echora (echora.rs). Its line starts are measured, not the
   * LRC's, and it times held vowels itself, so MMS-era display patches
   * leave its words alone. */
  echora?: boolean;
}

export interface LyricLine {
  /** Line start in ms. */
  t: number;
  text: string;
  /** Present on synthesized instrumental-break rows only: the ms the break
   * ends (the next line's start, or track end for the outro). The row
   * renders as the five-dot countdown instead of text. */
  end?: number;
  /** Break rows only: found in the word timing, a long silence the LRC
   * doesn't mark (`restBreaks`). Re-derived on every attach. */
  heard?: true;
  /** Break rows only: the LRC's blank stamp, when the words heard the
   * singer carry on past it and the row now opens later (`restBreaks`). */
  marker?: number;
  words?: LyricWord[];
  /** Display fallback only; saved acoustic timing is never rewritten. */
  alignmentFallback?: "missing" | "invalid" | "unsure" | "plain";
  /** The listener fixed this line by hand. */
  fixed?: "timed" | "plain";
  /** Repeated-oh backing phrase spans the source line, not its printed tail. */
  backingPhrase?: { textStart: number; t: number; end: number };
}

/** A marked gap must run at least this long to earn a break row — short
 * fills (and every unmarked gap) keep the previous line current. Five
 * dots over 7s = 1.4s/dot, about the shortest cadence that still reads
 * as a countdown. */
const BREAK_MIN_MS = 7_000;
/** Dots per break row — the living separator's capsule count. */
export const BREAK_DOTS = 5;

/**
 * Parse LRC text into sorted timed lines with instrumental-break rows
 * synthesized where the singer has actually stopped. Handles multiple
 * timestamps per line (`[00:12.30][01:02.00]chorus`). Empty timestamped
 * lines (`[01:22.75] `) are uploader-marked vocal-end points — they pin a
 * break's exact start. Gaps without a marker keep the previous line
 * current: LRC has starts only, and a guessed sung hold was inventing
 * rest rows mid-phrase. An intro before the first line still
 * synthesizes — there is no previous lyric. A marked outro (empty stamp
 * after the last line) still synthesizes to track duration.
 */
export function parseLrc(lrc: string, durationMs: number): LyricLine[] {
  const lines: LyricLine[] = [];
  const markers: number[] = [];
  for (const raw of lrc.split(/\r?\n/)) {
    const stamps = [...raw.matchAll(/\[(\d+):(\d+(?:\.\d+)?)\]/g)];
    if (stamps.length === 0) continue;
    const text = raw.replace(/\[\d+:\d+(?:\.\d+)?\]/g, "").trim();
    for (const m of stamps) {
      const t = Math.round((Number(m[1]) * 60 + Number(m[2])) * 1000);
      if (text) lines.push({ t, text });
      else markers.push(t);
    }
  }
  lines.sort((a, b) => a.t - b.t);
  markers.sort((a, b) => a - b);
  // Pathological-upload guard: the caller caps the OUTPUT at 600 rows, but
  // synthesis cost is input-shaped (markers.find per line) — bound it here
  // so a thousands-of-stamps file can't stall the main thread first.
  lines.length = Math.min(lines.length, 600);
  markers.length = Math.min(markers.length, 600);
  return withBreaks(lines, markers, durationMs);
}

function withBreaks(lines: LyricLine[], markers: number[], durationMs: number): LyricLine[] {
  if (lines.length === 0) return lines;
  const out: LyricLine[] = [];
  // Intro: no previous lyric to keep current — the widget otherwise sits
  // with nothing highlighted until the first vocal (idx -1).
  if (lines[0].t >= BREAK_MIN_MS) out.push({ t: 0, text: "", end: lines[0].t });
  for (let i = 0; i < lines.length; i++) {
    // Mid-track and outro need an uploader empty-timestamp pin. LRC only
    // has line STARTS; guessing a ≤5s sung hold invented a rest row
    // mid-phrase whenever the next stamp was ≥12s away (a 13s vocal
    // hold). Short unmarked gaps already kept the previous line current;
    // long unmarked gaps now do the same. The outro's endpoint is the
    // track duration; a mismatched upload whose timeline overruns it
    // just skips the break (negative span below).
    const nextT = i + 1 < lines.length ? lines[i + 1].t : durationMs;
    const marker = markers.find((m) => m > lines[i].t && m < nextT);
    const phraseEnd = marker ?? nextT;
    // MMS cannot reliably time the sustained repeated vowel in standalone
    // "Oh-oh" phrases (Let Me In opening). Use the source phrase interval;
    // never reinterpret mixed lyrics/ad-libs or fabricate syllable onsets.
    // One hyphenated token preserves the existing span/wrapping structure.
    const phrase = /^\(?oh(?:-oh)+[.!?,]?\)?$/i.test(lines[i].text)
      && (i + 1 < lines.length || marker !== undefined)
      && Number.isFinite(phraseEnd) && phraseEnd > lines[i].t;
    const backing = /\(oh(?:[\s,-]+oh)+[.!?]?\)$/i.exec(lines[i].text);
    const hasEndpoint = (i + 1 < lines.length || marker !== undefined)
      && Number.isFinite(phraseEnd) && phraseEnd > lines[i].t;
    const line = backing && backing.index > 0 && lines[i].text.slice(0, backing.index).trim()
      && hasEndpoint ? { ...lines[i], backingPhrase: {
        textStart: backing.index, t: lines[i].t, end: phraseEnd,
      } } : lines[i];
    out.push(phrase ? { ...line, words: [{
      t: lines[i].t, text: lines[i].text, end: phraseEnd,
      line_t: lines[i].t, timing: "phrase",
    }] } : line);
    if (marker !== undefined && nextT - marker >= BREAK_MIN_MS) {
      out.push({ t: marker, text: "", end: nextT });
    }
  }
  return out;
}

/** Filled dots (0..BREAK_DOTS) for a break row at `positionMs`. The first
 * dot lights the moment the break starts (the countdown announces itself)
 * and each further dot at another fifth — the fifth lands at 80%, so the
 * full ladder has a beat on screen before the vocal returns. `leadMs` is
 * the same VOCAL_LEAD table value currentLineIndex uses — threaded as a
 * parameter so the dots and the row's `current` flag can never disagree
 * (dot 1 lands exactly when the row goes current, the handoff exactly when
 * it stops). */
export function breakDotsFilled(line: LyricLine, positionMs: number, leadMs: number): number {
  if (line.end === undefined) return 0;
  const p = positionMs + leadMs;
  const seg = (line.end - line.t) / BREAK_DOTS;
  if (seg <= 0) return BREAK_DOTS;
  return Math.min(Math.max(Math.floor((p - line.t) / seg) + 1, 0), BREAK_DOTS);
}

/** Ms of 1x playback until the next dot fills, or null when all are lit.
 * Shares breakDotsFilled's math so the scheduler and the render can never
 * disagree about a breakpoint (the msUntilNextLine discipline). */
export function msUntilNextDot(line: LyricLine, positionMs: number, leadMs: number): number | null {
  if (line.end === undefined) return null;
  const filled = breakDotsFilled(line, positionMs, leadMs);
  if (filled >= BREAK_DOTS) return null;
  const seg = (line.end - line.t) / BREAK_DOTS;
  return Math.max(line.t + filled * seg - leadMs - positionMs, 0);
}

/** The highlight leads the vocal by this much — SMTC positions lag what the
 * user actually hears, by a per-player amount: Apple Music floors its pushed
 * positions to whole seconds (up to ~1s behind the audio), Spotify pushes
 * ms-precise pairs. Values are pre-soak guesses — tune during the live soak.
 * One table, threaded as a parameter to both functions below, so the index
 * search and the boundary scheduler can never disagree about where a line
 * starts. */
export const VOCAL_LEAD_MS: Record<NowPlaying["player"], number> = {
  // The #22 soak showed the AM clock rides ~0.5–1s HOT (freeze-at-max +
  // 2000ms band ratchet the display above the floored reports) — that ride
  // already IS the lead. Start at 0; measure live before adding any.
  apple_music: 0,
  spotify: 50, // soak-tune: ms-precise timeline, lead only covers render lag
  other: 250,
  none: 250, // unreachable (no lyrics without a session) — table completeness
};

/** Line starts as the karaoke rows actually light up. The word driver paints
 * a row from its first word's onset (minus the word lead), and the aligner
 * often hears a line begin before its LRC stamp, so a long line used to stay
 * current while the next one was already filling (Thien, 2026-11-07). A row
 * becomes current at whichever comes first, its stamp or its first painted
 * word, and never at or before the previous row's start: words that would
 * leapfrog a line are implausible, so that line keeps its stamp. MMS rows are
 * never later than the stamp (its windows are cut at the stamps, so a late
 * entrance is the aligner's doubt). Echora rows can be: Echora times the
 * singing without the stamps, so its row waits for a line sung late, up to
 * the next row's stamp. */
export function wordTimedStarts(lines: LyricLine[], wordLeadMs: number): { t: number }[] {
  const out: { t: number }[] = [];
  let prev = Number.NEGATIVE_INFINITY;
  lines.forEach((line, i) => {
    let t = line.t;
    if (line.end === undefined && line.words?.length) {
      const onset = line.words.reduce((m, w) => Math.min(m, w.t), Infinity) - wordLeadMs;
      // Echora times the singing, not the LRC: its row also waits for a
      // line that starts after its stamp, so the row doesn't move on while
      // the previous line is still being sung (Thien, 2026-12-14: "it
      // doesn't feel like the echora model is the problem but palette").
      // Not past the next row's stamp, though: that row would then start
      // with it and this one would never be current.
      const echora = line.words.every(w => w.echora);
      const next = i + 1 < lines.length ? lines[i + 1].t : Number.POSITIVE_INFINITY;
      if (onset > prev && (onset < t || (echora && onset < next))) t = onset;
    }
    // A late Echora row can push past the next row's stamp; keep starts in
    // order (a no-op for MMS, whose rows only ever move earlier).
    t = Math.max(t, prev);
    out.push({ t });
    prev = t;
  });
  return out;
}

/** Index of the line active at `positionMs` (-1 before the first line). */
export function currentLineIndex(lines: readonly { t: number }[], positionMs: number, leadMs: number): number {
  const p = positionMs + leadMs;
  let lo = 0;
  let hi = lines.length - 1;
  let ans = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (lines[mid].t <= p) {
      ans = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return ans;
}

/** Ms of 1x playback until the line after `idx` becomes current, or null when
 * `idx` is the last line (nothing left to schedule). Guaranteed positive when
 * `idx === currentLineIndex(lines, positionMs)` — a position at the boundary
 * already belongs to the next line. */
export function msUntilNextLine(
  lines: readonly { t: number }[],
  idx: number,
  positionMs: number,
  leadMs: number,
): number | null {
  const next = lines[idx + 1];
  if (!next) return null;
  return Math.max(next.t - leadMs - positionMs, 0);
}

/** Keep existing word-sized spans (and wrapping) while mapping the backing
 * phrase's text sweep onto the source interval. These are display fractions,
 * not estimates of each sung syllable. Fail closed if source text differs. */
function backingWords(line: LyricLine, words: LyricWord[]): LyricWord[] {
  const phrase = line.backingPhrase;
  // Echora times the backing phrase itself (the patch is for MMS).
  if (!phrase || words.some(w => w.echora) || words.map(w => w.text).join("") !== line.text) return words;
  const size = line.text.length - phrase.textStart;
  const time = (offset: number) => phrase.t + (phrase.end - phrase.t) * (offset - phrase.textStart) / size;
  let offset = 0;
  return words.flatMap(word => {
    const start = offset;
    offset += word.text.length;
    // Already timed as a backing word (Echora): keep that timing.
    if (offset <= phrase.textStart || word.backing) return [word];
    const cut = Math.max(phrase.textStart - start, 0);
    const backing: LyricWord = { ...word, text: word.text.slice(cut),
      t: time(start + cut), end: time(offset), timing: "phrase", points: undefined };
    return cut ? [{ ...word, text: word.text.slice(0, cut), points: undefined }, backing] : [backing];
  });
}

/** A line whose words the review is this unsure of, on average (the
 * geometric mean of their support), is lit as a whole line on its stamp
 * instead of word by word. On JamendoLyrics (mix, re-look on) such lines
 * were 3.3% of lines and 46% of their words were more than 300 ms off;
 * from 0.35 to 0.5, 34%; over 0.9, 1%. Word timing that far off reads as
 * broken; a line lit on its stamp reads as plain lyrics. About 2% of the
 * lines in Thien's saves (2026-11-13).
 * docs/specs/2026-11-13-karaoke-unsure-lines.md. */
export const UNSURE_LINE_SUPPORT = 0.35;
/** Saved support is rounded to two decimals; a 0 is "under 0.005", not
 * certainty of being wrong (karaoke.rs SUPPORT_FLOOR). */
const SUPPORT_FLOOR = 0.05;

/** Geometric mean of the line's checked words' support, or undefined when
 * the review didn't check any. */
export function lineSupport(words: LyricWord[]): number | undefined {
  const logs = words.flatMap(w => w.support === undefined || !Number.isFinite(w.support)
    ? [] : [Math.log(Math.max(w.support, SUPPORT_FLOOR))]);
  if (!logs.length) return undefined;
  return Math.exp(logs.reduce((a, b) => a + b, 0) / logs.length);
}

/** Only unusable spans lose word rendering, and lines the review is so
 * unsure of that their word timing is more likely wrong than right.
 * Source-entry disagreements are resolved by the acoustic decoder, never by
 * replacing the animated lyric. */
function alignmentFallback(words: LyricWord[]): LyricLine["alignmentFallback"] {
  if (!words.length) return "missing";
  // The listener asked for this line lit whole on its stamp.
  if (words.some(w => w.fixed === "plain")) return "plain";
  if (words.some(w => !Number.isFinite(w.t) ||
    (w.end !== undefined && (!Number.isFinite(w.end) || w.end < w.t)))) return "invalid";
  const support = lineSupport(words);
  if (support !== undefined && support < UNSURE_LINE_SUPPORT) return "unsure";
  return undefined;
}

export function attachWords(input: LyricLine[], words: LyricWord[]): LyricLine[] {
  if (words.length === 0) return input;
  // Rests are re-derived from these words: drop the ones the last words
  // found and put marked rests back on their stamps.
  const lines = input.flatMap(l => l.heard ? []
    : l.marker !== undefined ? [unmark(l)] : [l]);
  // Explicit line ownership preserves source order even with overlapping voices.
  const source = words.every(w => w.line_t !== undefined)
    ? words : words.slice().sort((a, b) => a.t - b.t);
  // Words that name their line attach by stamp; older payloads without
  // line_t fall back to the time window (and can misfile a word that sits
  // before its stamp — the reason line_t exists).
  const attached = lines.map((line, i) => {
    if (line.end !== undefined) return line;
    const nextT = i + 1 < lines.length ? lines[i + 1].t : Number.POSITIVE_INFINITY;
    const mine = source.filter((w) =>
      w.line_t !== undefined ? w.line_t === line.t : w.t >= line.t && w.t < nextT,
    );
    // An "Oh-oh" line keeps its even sweep unless Echora timed it: MMS
    // couldn't time held vowels, Echora can.
    if (line.words?.[0]?.timing === "phrase" && !(mine.length && mine.every(w => w.echora))) return line;
    const fallback = alignmentFallback(mine);
    const fixed = mine.find(w => w.fixed)?.fixed;
    return fallback ? { ...line, words: undefined, alignmentFallback: fallback, fixed }
      : { ...line, words: fixed ? mine : backingWords(line, mine), alignmentFallback: undefined, fixed };
  });
  return restBreaks(attached);
}

function unmark({ marker, ...rest }: LyricLine): LyricLine {
  return { ...rest, t: marker ?? rest.t };
}

/** A heard rest opens this long after the last word's measured end, so a
 * held note the aligner cut a little short still finishes before the dots. */
const REST_AFTER_WORDS_MS = 500;

/** When the line's words stop: the latest word end, or undefined when the
 * line has no word timing (or a word without an end) to say so. */
function wordsEnd(line: LyricLine): number | undefined {
  const words = line.words;
  if (!words?.length || words.some(w => w.end === undefined)) return undefined;
  return words.reduce((m, w) => Math.max(m, w.end!), Number.NEGATIVE_INFINITY);
}

/** Instrumental breaks from the word timing. LRC marks a rest only where the
 * uploader typed a blank stamp, and most uploads don't, so a 20 s guitar
 * solo kept the last line lit with no dots (2026-12-11: 10 of 17 long
 * silences in 51 of Thien's synced songs were unmarked). Word timing hears
 * where the singer stops, which the stamps alone never could (the old hold
 * guess put dots mid-phrase), so:
 * - between two lines whose words leave at least BREAK_MIN_MS of silence, a
 *   rest row opens just after the last word and counts down to the next
 *   line's first word (or its stamp, if earlier);
 * - a marked rest the singer is still singing over opens when the words
 *   stop instead, or is dropped if that leaves under BREAK_MIN_MS.
 * Lines without word timing keep the LRC-only behaviour. */
function restBreaks(lines: LyricLine[]): LyricLine[] {
  const out: LyricLine[] = [];
  let sung: LyricLine | undefined;
  for (const line of lines) {
    const stop = sung && wordsEnd(sung);
    if (line.end !== undefined) {
      if (stop === undefined || stop <= line.t) out.push(line);
      else if (line.end - (stop + REST_AFTER_WORDS_MS) >= BREAK_MIN_MS) {
        out.push({ ...line, t: stop + REST_AFTER_WORDS_MS, marker: line.t });
      }
      sung = undefined;
      continue;
    }
    if (stop !== undefined) {
      const t = stop + REST_AFTER_WORDS_MS;
      const back = line.words?.length
        ? Math.min(line.t, line.words.reduce((m, w) => Math.min(m, w.t), Infinity))
        : line.t;
      if (back - t >= BREAK_MIN_MS) out.push({ t, text: "", end: back, heard: true });
    }
    out.push(line);
    sung = line;
  }
  return out;
}

export function currentWordIndex(words: LyricWord[], positionMs: number, leadMs: number): number {
  const p = positionMs + leadMs;
  let lo = 0;
  let hi = words.length - 1;
  let ans = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (words[mid].t <= p) {
      ans = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return ans;
}

/** Onset flash for short Latin that does not own its measured span. */
export const WORD_ATTACK_MS = 90;

export function wordWipe(
  words: LyricWord[],
  positionMs: number,
  leadMs: number,
): { index: number; frac: number } | null {
  if (words.length === 0) return null;
  const i = currentWordIndex(words, positionMs, leadMs);
  if (i < 0) return null;
  return { index: i, frac: wordWipeFraction(words[i], positionMs, leadMs, words[i + 1]?.t) };
}

type WordPoint = { t: number; fraction: number };

type WordFill = {
  start: number;
  end: number;
} & (
  | { kind: "instant" }
  | { kind: "attack" }
  | { kind: "span" }
  | { kind: "points"; points: readonly WordPoint[] }
);

export function validWordPoints(w: LyricWord, end: number): WordPoint[] | undefined {
  const points = w.points;
  return w.timing !== "phrase" && points && points.length >= 2 &&
    points[0].t === w.t && points[0].fraction === 0 &&
    points[points.length - 1].t === end && points[points.length - 1].fraction === 1 &&
    points.every((point, i) => Number.isFinite(point.t) && Number.isFinite(point.fraction) &&
      point.fraction >= 0 && point.fraction <= 1 &&
      (i === 0 || (point.t >= points[i - 1].t && point.fraction >= points[i - 1].fraction)))
    ? points : undefined;
}

// Must match src-tauri/src/align.rs is_syllable_char.
const SYLLABLE_CHAR_RANGES: readonly (readonly [number, number])[] = [
  [0xAC00, 0xD7A3],
  [0x1100, 0x11FF],
  [0x3130, 0x318F],
  [0x4E00, 0x9FFF],
  [0x3400, 0x4DBF],
  [0x3040, 0x30FF],
];

function isSyllableScriptBlock(text: string): boolean {
  const t = text.trim();
  if (t.length === 0) return false;
  for (const c of t) {
    const cp = c.codePointAt(0);
    if (cp === undefined) return false;
    if (!SYLLABLE_CHAR_RANGES.some(([lo, hi]) => cp >= lo && cp <= hi)) return false;
  }
  return true;
}

function isLatinLong(text: string): boolean {
  return /^[\x00-\x7f]*$/.test(text) &&
    /^[^a-z]*[a-z][a-z'-]{3,}[^a-z]*$/i.test(text);
}

function resolveFill(w: LyricWord, nextT?: number): WordFill {
  const measured = w.end ?? nextT;
  if (measured === undefined) return { kind: "instant", start: w.t, end: w.t };
  const points = validWordPoints(w, measured);
  if (points) {
    const end = points.find(point => point.fraction === 1)!.t;
    return { kind: "points", start: w.t, end, points };
  }
  const span = Math.max(measured - w.t, 1);
  if (w.timing === "phrase" || isSyllableScriptBlock(w.text) || isLatinLong(w.text)) {
    return { kind: "span", start: w.t, end: w.t + span };
  }
  return { kind: "attack", start: w.t, end: w.t + Math.min(WORD_ATTACK_MS, span) };
}

function sampleFill(fill: WordFill, clock: number): number {
  if (clock < fill.start) return 0;
  if (clock >= fill.end) return 1;
  switch (fill.kind) {
    case "instant":
      return 1;
    case "attack": {
      const u = (clock - fill.start) / (fill.end - fill.start);
      return 1 - (1 - u) ** 3;
    }
    case "span":
      return (clock - fill.start) / (fill.end - fill.start);
    case "points": {
      let a = fill.points[0];
      for (let i = 1; i < fill.points.length; i++) {
        // CTC often emits a letter for one frame, then blanks during its hold.
        // Fill that letter through the hold, up to the next letter's onset.
        // Keep the first 100% checkpoint so completion bloom never moves later.
        while (fill.points[i].fraction < 1 && i + 1 < fill.points.length &&
          fill.points[i + 1].fraction === fill.points[i].fraction) i++;
        const b = fill.points[i];
        if (clock < b.t) {
          const u = Math.max(0, (clock - a.t) / Math.max(b.t - a.t, 1));
          // A gentle lag gives held letters weight without adding clock delay.
          // The curve keeps moving throughout and meets the next onset exactly.
          const eased = u - 0.12 * Math.sin(Math.PI * u);
          return a.fraction + (b.fraction - a.fraction) * eased;
        }
        a = b;
      }
      return 1;
    }
  }
}

/** Song-clock instant at which this word's displayed fill reaches 100%. */
export function wordFillEnd(w: LyricWord, nextT?: number): number {
  return resolveFill(w, nextT).end;
}

/** Each span owns its progress: simultaneous voices cannot share a cursor. */
export function wordWipeFraction(w: LyricWord, positionMs: number, leadMs: number, nextT?: number): number {
  return sampleFill(resolveFill(w, nextT), positionMs + leadMs);
}
