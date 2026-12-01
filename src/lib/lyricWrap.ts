/*
 * Line-wrapping help for untimed lyric rows (Thien, 2026-11-06). Chromium
 * breaks after a hyphen, so "dreaming of you (oh-oh)" could end a row on
 * "(oh-" and strand "oh)" alone on the next. A short parenthetical ad-lib is
 * kept together as one unit; a long one could overflow the row as a single
 * unit, so it may still wrap at its spaces and only its hyphenated words are
 * held together. Pure text in, segments out: the same text always wraps the
 * same way, current line or not.
 */

/** Longest parenthetical (brackets included) kept on one row. About half a
 * compact row, so a kept unit can always fit on a row of its own. */
export const MAX_KEPT_PAREN = 24;

export interface WrapSegment {
  text: string;
  /** Render as white-space: nowrap. */
  keep: boolean;
}

const PAREN = /\([^()]*\)|（[^（）]*）/g;
const HYPHENATED = /\S*[-‐]\S*/g;

function holdHyphenated(text: string, out: WrapSegment[]): void {
  let last = 0;
  for (const m of text.matchAll(HYPHENATED)) {
    if (m.index > last) out.push({ text: text.slice(last, m.index), keep: false });
    out.push({ text: m[0], keep: true });
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push({ text: text.slice(last), keep: false });
}

export function lyricWrapSegments(text: string): WrapSegment[] {
  const out: WrapSegment[] = [];
  let last = 0;
  for (const m of text.matchAll(PAREN)) {
    if (m.index > last) out.push({ text: text.slice(last, m.index), keep: false });
    if ([...m[0]].length <= MAX_KEPT_PAREN) out.push({ text: m[0], keep: true });
    else holdHyphenated(m[0], out);
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push({ text: text.slice(last), keep: false });
  return out;
}

const HANGUL = /[ᄀ-ᇿ㄰-㆏가-힯]/;
const KANA_OR_HAN = /[぀-ヿ㐀-䶿一-鿿]/;

/** True for a line with Hangul and no Japanese/Chinese. Such a line gets
 * word-break: keep-all so a Korean word never splits between syllables.
 * keep-all would also stop breaks inside Japanese and Chinese, which have
 * no spaces to break at, so a line with any kana or Han keeps the default. */
export function keepHangulWords(text: string): boolean {
  return HANGUL.test(text) && !KANA_OR_HAN.test(text);
}

/*
 * Phrase-aware wrapping (Thien, 2026-11-29, from an Apple Music critique:
 * "I'm a little bit / curious about you / now, baby" breaks where the singer
 * breathes, not where the width runs out). A line is cut into phrases: at
 * the pauses its word timing shows, and after phrase punctuation. A phrase
 * short enough to always fit on a row is held together (white-space:
 * nowrap), so when the line has to wrap it wraps between phrases. Nothing
 * forces a break: a line that fits stays on one row, and a phrase too long
 * for a row wraps as before. Never splits a line into separate lines.
 */

/** Longest phrase held on one row, in width units (a CJK or Hangul glyph is
 * two, anything else one). About 30 Latin characters fit a compact 17px row
 * with room to spare, so a held phrase never overflows. */
export const MAX_KEPT_PHRASE = 30;
/** A pause at least this long between two sung words ends a phrase. Same
 * gap the letter cursor treats as a real silence (lineCursor.ts). */
export const PHRASE_PAUSE_MS = 220;

const WIDE = /[ᄀ-ᇿ㄰-㆏가-힯぀-ヿ㐀-䶿一-鿿＀-￯]/;
/** A word or chunk ending a phrase: a comma, semicolon, colon, closing
 * punctuation or a dash, Latin or CJK. */
const PHRASE_END = /(?:[,;:!?…、。，；：！？]|(?:^|\s)[—–])["'”’)）]?$/;

export function widthUnits(text: string): number {
  let n = 0;
  for (const ch of text) n += WIDE.test(ch) ? 2 : 1;
  return n;
}

/** Group a timed line's words into phrases, as runs of word indices. */
export function wordPhrases(words: readonly { t: number; end?: number; text: string }[]): number[][] {
  const out: number[][] = [];
  let cur: number[] = [];
  words.forEach((w, i) => {
    cur.push(i);
    const next = words[i + 1];
    const pause = next !== undefined && next.t - Math.max(w.end ?? w.t, w.t) >= PHRASE_PAUSE_MS;
    if (next === undefined || pause || PHRASE_END.test(w.text.trimEnd())) {
      out.push(cur);
      cur = [];
    }
  });
  return out;
}

/** True when a phrase of this text is held on one row. */
export function keepPhrase(text: string): boolean {
  return widthUnits(text.trim()) <= MAX_KEPT_PHRASE;
}

/** Cut an untimed line's text into phrases after phrase punctuation; each
 * phrase keeps its trailing space, so joining them gives the text back. */
export function textPhrases(text: string): string[] {
  const out: string[] = [];
  let last = 0;
  for (const m of text.matchAll(/(?:[,;:!?…、。，；：！？]["'”’)）]?|\s[—–])\s+/g)) {
    const end = m.index + m[0].length;
    out.push(text.slice(last, end));
    last = end;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
