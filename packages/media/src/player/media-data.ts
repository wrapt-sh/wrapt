/** Peaks, thumbnails, the speaker timeline and caption cues: parsing and lookup. Pure. */

/** BBC audiowaveform JSON (version 2): `data` holds `min, max` pairs. */
export interface Peaks {
  bits: number;
  data: number[];
}

/** The largest swing (0..1) of the peaks between two fractions of a part. */
export function swingBetween(peaks: Peaks, from: number, to: number): number {
  const pairs = Math.floor(peaks.data.length / 2);
  if (pairs === 0) return 0;
  const scale = 2 ** (peaks.bits - 1);
  const a = Math.min(pairs - 1, Math.max(0, Math.floor(from * pairs)));
  const b = Math.min(pairs, Math.max(a + 1, Math.ceil(to * pairs)));
  let swing = 0;
  for (let j = a; j < b; j += 1) {
    swing = Math.max(swing, Math.abs(peaks.data[2 * j] ?? 0), Math.abs(peaks.data[2 * j + 1] ?? 0));
  }
  return Math.min(1, swing / scale);
}

export function parsePeaks(json: unknown): Peaks | undefined {
  if (typeof json !== 'object' || json === null) return undefined;
  const { data, bits } = json as { data?: unknown; bits?: unknown };
  if (!Array.isArray(data) || data.some((v) => typeof v !== 'number')) return undefined;
  return { data: data as number[], bits: typeof bits === 'number' ? bits : 16 };
}

/** One thumbnail cue: the sprite and the tile in it, for a span of the part. */
export interface ThumbCue {
  startMs: number;
  endMs: number;
  url: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

const TS = /(?:(\d+):)?(\d{2}):(\d{2})\.(\d{3})/;
export function parseTimestamp(text: string): number | undefined {
  const m = TS.exec(text);
  if (!m) return undefined;
  return ((Number(m[1] ?? 0) * 60 + Number(m[2])) * 60 + Number(m[3])) * 1000 + Number(m[4]);
}

/** `thumbs.vtt`: cues whose payload is `sprite.jpg#xywh=x,y,w,h`, relative to the VTT's URL. */
export function parseThumbs(vtt: string, vttUrl: string): ThumbCue[] {
  const cues: ThumbCue[] = [];
  for (const block of vtt.replaceAll('\r', '').split('\n\n')) {
    const lines = block.split('\n').filter((l) => l.trim() !== '');
    const at = lines.findIndex((l) => l.includes('-->'));
    const timing = lines[at];
    const payload = lines[at + 1];
    if (!timing || !payload) continue;
    const [a, b] = timing.split('-->');
    const start = parseTimestamp(a ?? '');
    const end = parseTimestamp(b ?? '');
    const m = /^(.*)#xywh=(\d+),(\d+),(\d+),(\d+)/.exec(payload.trim());
    if (start === undefined || end === undefined || !m) continue;
    const base = new URL(vttUrl, 'http://placeholder.invalid/');
    const resolved = new URL(m[1] ?? '', base);
    const url =
      resolved.origin === 'http://placeholder.invalid'
        ? resolved.pathname + resolved.search
        : resolved.href;
    cues.push({
      startMs: start,
      endMs: end,
      url,
      x: Number(m[2]),
      y: Number(m[3]),
      w: Number(m[4]),
      h: Number(m[5]),
    });
  }
  return cues;
}

export function thumbAt(cues: readonly ThumbCue[], ms: number): ThumbCue | undefined {
  let found: ThumbCue | undefined;
  for (const c of cues) {
    if (c.startMs <= ms) found = c;
    else break;
  }
  return found && ms <= found.endMs + 1 ? found : (found ?? cues[0]);
}

/** An interval on the playback clock (`timeline.json`). */
export interface Interval {
  speaker: string;
  start_ms: number;
  end_ms: number;
}
export interface Timeline {
  speaking: Interval[];
  screen: Interval[];
  presence: Interval[];
}

export function parseTimeline(json: unknown): Timeline {
  const read = (v: unknown): Interval[] =>
    Array.isArray(v)
      ? (v as unknown[]).filter(
          (i): i is Interval =>
            typeof i === 'object' &&
            i !== null &&
            typeof (i as Interval).start_ms === 'number' &&
            typeof (i as Interval).end_ms === 'number',
        )
      : [];
  const o = (typeof json === 'object' && json !== null ? json : {}) as Record<string, unknown>;
  return { speaking: read(o.speaking), screen: read(o.screen), presence: read(o.presence) };
}

/** The interval that holds `ms` (start inclusive, end exclusive). */
export function intervalAt(list: readonly Interval[], ms: number): Interval | undefined {
  return list.find((i) => ms >= i.start_ms && ms < i.end_ms);
}

/** A caption cue's voice span: `<v Maya Chen>Text` becomes the speaker and the text. */
export function splitVoice(raw: string): { speaker: string | undefined; text: string } {
  const m = /^<v(?:\.[^\s>]+)?\s+([^>]*)>([\s\S]*?)(?:<\/v>)?$/.exec(raw.trim());
  const strip = (s: string): string =>
    s
      .replace(/<[^>]+>/g, '')
      .replaceAll('\n', ' ')
      .trim();
  return m
    ? { speaker: (m[1] ?? '').trim() || undefined, text: strip(m[2] ?? '') }
    : { speaker: undefined, text: strip(raw) };
}

/** `mm:ss` (the mockup's `mmss`: minutes keep counting past an hour). */
export function mmss(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const two = (n: number): string => String(n).padStart(2, '0');
  return `${two(Math.floor(s / 60))}:${two(s % 60)}`;
}

/** Spoken form for `aria-valuetext`: "12 minutes 34 seconds". */
export function spoken(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor(s / 60) % 60;
  const sec = s % 60;
  const unit = (n: number, word: string): string => `${String(n)} ${word}${n === 1 ? '' : 's'}`;
  return [
    h > 0 ? unit(h, 'hour') : '',
    h > 0 || m > 0 ? unit(m, 'minute') : '',
    unit(sec, 'second'),
  ]
    .filter(Boolean)
    .join(' ');
}
