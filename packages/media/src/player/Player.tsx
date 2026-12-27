import { Button, Icon } from '@wrapt/ui';
import { Check, Link2, Maximize, Pause, Play } from 'lucide-react';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
} from 'react';
import { partAt } from './clock';
import { useControllerState, type MediaController } from './controller';
import { usePlayerHotkeys } from './hotkeys';
import {
  intervalAt,
  mmss,
  parsePeaks,
  parseThumbs,
  parseTimeline,
  spoken,
  splitVoice,
  swingBetween,
  thumbAt,
  type Peaks,
  type ThumbCue,
  type Timeline,
} from './media-data';
import { useRemote } from './remote';
import './player.css';

/** One part of the recording as the player shows it (the module maps its manifest to this). */
export interface PlayerPart {
  id: string;
  /** Where the part starts on the playback clock, ms. */
  offsetMs: number;
  durationMs: number;
  hls: string;
  hasVideo: boolean;
  captionsUrl?: string | undefined;
  peaksUrl?: string | undefined;
  thumbsUrl?: string | undefined;
}
/** A pause between two parts, drawn as a marker on the waveform. */
export interface PlayerGap {
  /** The playback time of the boundary, ms. */
  atMs: number;
  /** "Recording paused 11:20 to 11:23". */
  label: string;
}
export interface PlayerChapter {
  /** The start on the playback clock, ms. */
  playbackMs: number;
  title: string;
}

export interface PlayerProps {
  controller: MediaController;
  parts: readonly PlayerPart[];
  gaps: readonly PlayerGap[];
  chapters: readonly PlayerChapter[];
  title: string;
  /** "<n> on the call". */
  participants: number;
  timelineUrl?: string | null | undefined;
  /** Another tab is showing: the element stays mounted, the keys stand down. */
  hidden?: boolean;
  /** Shows "Copy link at current time"; gets the playback time in seconds. */
  onCopyLink?: ((seconds: number) => void | Promise<void>) | undefined;
}

const BARS = 140;
const toTimeline = async (r: Response): Promise<Timeline> => parseTimeline(await r.json());
const toPeaks = async (r: Response): Promise<Peaks | undefined> => parsePeaks(await r.json());

/** Hidden tracks load and fire `cuechange`; our overlay draws the cue (ADR-0024). */
const hide = (text: TextTrack): void => {
  text.mode = 'hidden';
};

/** Active caption cue of the hidden `<track>`: the speaker of its voice span and the text. */
function useActiveCaption(track: HTMLTrackElement | null, url: string | undefined) {
  const [cue, setCue] = useState<{ speaker: string | undefined; text: string }>();
  useEffect(() => {
    const text = track?.track;
    if (!text) return;
    hide(text);
    const read = (): void => {
      const active = text.activeCues ? Array.from(text.activeCues) : [];
      const last = active[active.length - 1] as VTTCue | undefined;
      setCue(last ? splitVoice(last.text) : undefined);
    };
    text.addEventListener('cuechange', read);
    read();
    return () => {
      text.removeEventListener('cuechange', read);
      setCue(undefined);
    };
  }, [track, url]);
  return cue;
}

const hue = (name: string): number => {
  let h = 2166136261;
  for (let i = 0; i < name.length; i += 1) h = Math.imul(h ^ name.charCodeAt(i), 16777619);
  return Math.abs(h) % 360;
};
const initials = (name: string): string =>
  name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => w[0]?.toUpperCase() ?? '')
    .join('');

/** The mockup's tile grid, for a recording without video. */
function Tiles({
  timeline,
  speaker,
}: {
  timeline: Timeline | undefined;
  speaker: string | undefined;
}) {
  const names = [...new Set(timeline?.speaking.map((i) => i.speaker) ?? [])];
  const cols = names.length <= 1 ? 1 : names.length <= 4 ? 2 : 3;
  return (
    <div className="wrapt-grid" style={{ '--cols': cols } as React.CSSProperties}>
      {names.map((name) => (
        <div
          key={name}
          className={`wrapt-tile${name === speaker ? ' on' : ''}`}
          style={{ '--h': hue(name) } as React.CSSProperties}
        >
          <span className="face">{initials(name)}</span>
          <span className="nm">{name}</span>
        </div>
      ))}
    </div>
  );
}

function Stage({
  controller,
  parts,
  title,
  participants,
  timeline,
}: Pick<PlayerProps, 'controller' | 'parts' | 'title' | 'participants'> & {
  timeline: Timeline | undefined;
}) {
  const time = useControllerState(controller, (s) => Math.floor(s.time * 1000));
  const part = useControllerState(controller, (s) => s.part);
  const captions = useControllerState(controller, (s) => s.captions);
  const error = useControllerState(controller, (s) => s.error);
  const buffering = useControllerState(controller, (s) => s.buffering);
  const current = parts[part];
  const [track, setTrack] = useState<HTMLTrackElement | null>(null);
  const cue = useActiveCaption(track, current?.captionsUrl);
  const sharing = timeline ? intervalAt(timeline.screen, time) : undefined;
  const speaking = timeline ? intervalAt(timeline.speaking, time) : undefined;
  const noVideo = current !== undefined && !current.hasVideo;
  const stageRef = useCallback(
    (el: HTMLDivElement | null) => {
      controller.setStage(el);
    },
    [controller],
  );
  const videoRef = useCallback(
    (el: HTMLVideoElement | null) => {
      controller.bind(el);
    },
    [controller],
  );
  return (
    <div className="wrapt-stage" ref={stageRef} aria-label="Video recording">
      {/* eslint-disable-next-line jsx-a11y/media-has-caption -- the captions <track> is rendered when the part has a captions URL */}
      <video
        ref={videoRef}
        playsInline
        preload="metadata"
        hidden={noVideo}
        onClick={controller.toggle}
      >
        {current?.captionsUrl && (
          <track
            key={current.captionsUrl}
            ref={setTrack}
            kind="captions"
            srcLang="en"
            label="English"
            src={current.captionsUrl}
            onError={() => {
              // A <track> cannot say why it failed: ask the server before fetching grants again.
              const url = current.captionsUrl;
              if (!url) return;
              void fetch(url, { credentials: 'include', method: 'HEAD' })
                .then((r) => {
                  if (r.status === 403) controller.refreshGrants();
                })
                .catch(() => undefined);
            }}
          />
        )}
      </video>
      {noVideo && <Tiles timeline={timeline} speaker={speaking?.speaker} />}
      <div className="wrapt-stage-top">
        <span className="rec">
          <i />
          REC
        </span>
        <span className="ttl">{title}</span>
        <span className="spacer" />
        <span>
          {sharing
            ? `${sharing.speaker} is sharing a screen`
            : `${String(participants)} on the call`}
        </span>
      </div>
      {captions && cue && cue.text !== '' && (
        <div className="wrapt-cap">
          {cue.speaker && <b>{cue.speaker}</b>} {cue.text}
        </div>
      )}
      {error ? (
        <div role="alert" className="wrapt-stage-note">
          {error}
        </div>
      ) : (
        buffering && (
          <div role="status" className="wrapt-stage-note">
            Buffering…
          </div>
        )
      )}
    </div>
  );
}

function Waveform({
  controller,
  parts,
  gaps,
  chapters,
}: Pick<PlayerProps, 'controller' | 'parts' | 'gaps' | 'chapters'>) {
  const time = useControllerState(controller, (s) => s.time);
  const total = useControllerState(controller, (s) => s.duration);
  const [peaks, setPeaks] = useState<(Peaks | undefined)[]>([]);
  const peakKey = parts.map((p) => p.peaksUrl ?? '').join('|');
  useEffect(() => {
    const abort = new AbortController();
    void Promise.all(
      parts.map(async (p) => {
        if (!p.peaksUrl) return undefined;
        try {
          const r = await fetch(p.peaksUrl, { credentials: 'include', signal: abort.signal });
          return r.ok ? await toPeaks(r) : undefined;
        } catch {
          return undefined;
        }
      }),
    ).then((all) => {
      if (!abort.signal.aborted) setPeaks(all);
    });
    return () => {
      abort.abort();
    };
    // The URLs identify the peaks.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [peakKey]);

  const heights = useMemo(() => {
    const totalMs = total * 1000;
    return Array.from({ length: BARS }, (_, i) => {
      if (totalMs <= 0) return 0.2;
      const t0 = (i / BARS) * totalMs;
      const t1 = ((i + 1) / BARS) * totalMs;
      const index = partAt(parts, (t0 + t1) / 2);
      const part = parts[index];
      const data = peaks[index];
      if (!part || !data || part.durationMs <= 0) return 0.2;
      const f0 = (t0 - part.offsetMs) / part.durationMs;
      const f1 = (t1 - part.offsetMs) / part.durationMs;
      return swingBetween(data, Math.max(0, f0), Math.min(1, f1));
    });
  }, [peaks, parts, total]);

  const [hover, setHover] = useState<{ x: number; seconds: number }>();
  const [cues, setCues] = useState<Record<string, ThumbCue[]>>({});
  const hoverPart = hover ? parts[partAt(parts, hover.seconds * 1000)] : undefined;
  const thumbsUrl = hoverPart?.hasVideo ? hoverPart.thumbsUrl : undefined;
  useEffect(() => {
    if (!thumbsUrl || cues[thumbsUrl]) return;
    const abort = new AbortController();
    void fetch(thumbsUrl, { credentials: 'include', signal: abort.signal })
      .then((r) => {
        if (r.status === 403) controller.refreshGrants();
        return r.ok ? r.text() : Promise.reject(new Error(String(r.status)));
      })
      .then((text) => {
        setCues((c) => ({ ...c, [thumbsUrl]: parseThumbs(text, thumbsUrl) }));
      })
      .catch(() => undefined);
    return () => {
      abort.abort();
    };
  }, [thumbsUrl, cues, controller]);
  const thumb =
    hover && hoverPart && thumbsUrl
      ? thumbAt(cues[thumbsUrl] ?? [], hover.seconds * 1000 - hoverPart.offsetMs)
      : undefined;

  const at = (event: {
    clientX: number;
    currentTarget: Element;
  }): { x: number; seconds: number } => {
    const rect = event.currentTarget.getBoundingClientRect();
    const x = Math.min(rect.width, Math.max(0, event.clientX - rect.left));
    return { x, seconds: rect.width > 0 ? (x / rect.width) * total : 0 };
  };
  const playedBars = total > 0 ? Math.floor((time / total) * BARS) : 0;
  const chapter = [...chapters].reverse().find((c) => c.playbackMs <= time * 1000);
  const onKey = (event: KeyboardEvent<HTMLDivElement>): void => {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const to =
      event.key === 'Home'
        ? 0
        : event.key === 'End'
          ? total
          : event.key === 'PageUp'
            ? time + 60
            : event.key === 'PageDown'
              ? time - 60
              : undefined;
    if (to === undefined) return;
    event.preventDefault();
    controller.seek(to);
  };

  return (
    <div
      className="wrapt-wave"
      role="slider"
      tabIndex={0}
      aria-label="Recording position"
      aria-valuemin={0}
      aria-valuemax={Math.floor(total)}
      aria-valuenow={Math.floor(time)}
      aria-valuetext={`${spoken(time)}${chapter ? `, chapter: ${chapter.title}` : ''}`}
      title="Jump to a point in the recording"
      onClick={(event) => {
        controller.seek(at(event).seconds);
      }}
      onPointerMove={(event: PointerEvent<HTMLDivElement>) => {
        setHover(at(event));
      }}
      onPointerLeave={() => {
        setHover(undefined);
      }}
      onKeyDown={onKey}
    >
      {heights.map((h, i) => (
        <i
          key={i}
          className={i < playedBars ? 'p' : undefined}
          style={{ height: `${String(Math.round(10 + h * 85))}%` }}
        />
      ))}
      {chapters.map((c) => (
        <span
          key={`${String(c.playbackMs)}-${c.title}`}
          className="ch"
          style={{ left: `${String(total > 0 ? (c.playbackMs / 1000 / total) * 100 : 0)}%` }}
        />
      ))}
      {gaps.map((g) => (
        <span
          key={g.atMs}
          className="gap"
          title={g.label}
          style={{ left: `${String(total > 0 ? (g.atMs / 1000 / total) * 100 : 0)}%` }}
        />
      ))}
      {hover && (
        <div className="wrapt-wave-tip" data-testid="wave-tip" style={{ left: hover.x }}>
          {thumb && (
            <div
              className="thumb"
              data-testid="wave-thumb"
              style={{
                width: thumb.w,
                height: thumb.h,
                backgroundImage: `url(${thumb.url})`,
                backgroundPosition: `${String(-thumb.x)}px ${String(-thumb.y)}px`,
              }}
            />
          )}
          <span>{mmss(hover.seconds)}</span>
        </div>
      )}
    </div>
  );
}

/**
 * The recording (mockup `meetingRecording`): the stage with its overlays, the player row and the
 * chapters. The `<video>` belongs to the controller, so it can stay mounted (hidden) while another
 * tab shows.
 */
export function Player({
  controller,
  parts,
  gaps,
  chapters,
  title,
  participants,
  timelineUrl,
  hidden = false,
  onCopyLink,
}: PlayerProps) {
  const root = useRef<HTMLElement>(null);
  usePlayerHotkeys(controller, root, !hidden);
  const timeline = useRemote(timelineUrl, toTimeline);
  const playing = useControllerState(controller, (s) => s.playing);
  const time = useControllerState(controller, (s) => Math.floor(s.time));
  const duration = useControllerState(controller, (s) => Math.floor(s.duration));
  const rate = useControllerState(controller, (s) => s.rate);
  const captions = useControllerState(controller, (s) => s.captions);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const id = window.setTimeout(() => {
      setCopied(false);
    }, 2000);
    return () => {
      window.clearTimeout(id);
    };
  }, [copied]);

  return (
    <section ref={root} className="wrapt-player" aria-label="Recording" hidden={hidden}>
      <Stage
        controller={controller}
        parts={parts}
        title={title}
        participants={participants}
        timeline={timeline}
      />
      <div className="wrapt-player-row">
        <button
          type="button"
          className="wrapt-play"
          aria-label={`${playing ? 'Pause' : 'Play'} recording`}
          onClick={controller.toggle}
        >
          <Icon icon={playing ? Pause : Play} size={13} />
        </button>
        <Waveform controller={controller} parts={parts} gaps={gaps} chapters={chapters} />
        <span className="wrapt-time">
          {mmss(time)} / {mmss(duration)}
        </span>
        <span className="wrapt-pctl">
          {onCopyLink && (
            <Button
              size="sm"
              variant="ghost"
              aria-label="Copy link at current time"
              title={copied ? 'Copied' : 'Copy link at current time'}
              onClick={() => {
                void Promise.resolve(onCopyLink(controller.getState().time)).then(() => {
                  setCopied(true);
                });
              }}
            >
              <Icon icon={copied ? Check : Link2} size={14} />
            </Button>
          )}
          <Button
            size="sm"
            variant="ghost"
            className="font-mono"
            aria-label={`Playback speed ${String(rate)}x`}
            onClick={controller.cycleRate}
          >
            {rate}×
          </Button>
          <Button
            size="sm"
            variant={captions ? 'default' : 'ghost'}
            aria-pressed={captions}
            aria-label="Captions"
            title="Captions"
            onClick={controller.toggleCaptions}
          >
            CC
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-label="Full screen"
            onClick={controller.toggleFullscreen}
          >
            <Icon icon={Maximize} size={14} />
          </Button>
        </span>
      </div>
      {chapters.length > 0 && (
        <div className="wrapt-chapters">
          {chapters.map((c) => (
            <button
              key={`${String(c.playbackMs)}-${c.title}`}
              type="button"
              onClick={() => {
                controller.seek(c.playbackMs / 1000);
              }}
            >
              <span className="mono">{mmss(c.playbackMs / 1000)}</span>
              {c.title}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}
