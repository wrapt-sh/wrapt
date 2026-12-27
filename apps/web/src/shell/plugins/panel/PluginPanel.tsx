import type { MessagePortLike } from '@wrapt/plugin-panel-sdk';
import {
  createHandshake,
  createHostRouter,
  type FrameWindowLike,
  type HostRouter,
} from '@wrapt/plugin-panel-sdk/host';
import { Button } from '@wrapt/ui';
import { Lock, TriangleAlert } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { PlatformApi } from '@/data/api';
import { createPanelHandlers } from './panel-handlers';
import { useResolvedTheme } from './use-resolved-theme';

/** How long a frame may stay silent before the panel counts as not reachable. */
export const PANEL_UNREACHABLE_MS = 10_000;
/** The frame's height until the panel asks for another (mockup `.plg-frame-body`). */
export const DEFAULT_PANEL_HEIGHT = 460;

/** The channel the host keeps with a frame. A real one is `createHandshake`'s. */
export interface PanelChannel {
  port: MessagePortLike;
  nonce: string;
}

export interface PluginPanelProps {
  /** The plugin id; the panel's data calls reach this plugin only. */
  plugin: string;
  /** The panel's title. */
  title: string;
  /** The absolute iframe source from the availability answer. */
  url: string;
  api: PlatformApi;
  /** Goes to a Wrapt path the panel asked for (already checked against the allow-list). */
  onNavigate: (path: string) => void;
  /** "Open plugin settings" in the unreachable state; left out for a person who cannot. */
  onOpenSettings?: () => void;
  /** Starts the handshake with a frame window. Tests inject a fake; default `createHandshake`. */
  createChannel?: (frameWindow: FrameWindowLike) => PanelChannel;
  /** Test seam for the unreachable timer; default 10 s. */
  unreachableMs?: number;
  /** "Reload" in the blocked state; default reloads the page. Tests inject a spy. */
  onReload?: () => void;
}

function reloadPage(): void {
  window.location.reload();
}

function hostAndPath(url: string): { host: string; path: string } {
  try {
    const parsed = new URL(url);
    return { host: parsed.host, path: parsed.pathname };
  } catch {
    return { host: url, path: '' };
  }
}

function Skeleton() {
  return (
    <div
      aria-busy="true"
      aria-label="Loading panel"
      role="status"
      className="absolute inset-0 flex flex-col gap-3.5 bg-surface px-5 py-5.5"
    >
      {['38%', '92%', '92%', '92%', '70%'].map((width, index) => (
        <i
          key={`${width}-${String(index)}`}
          style={{ width }}
          className="block h-3.5 animate-pulse rounded-xs bg-sunken motion-reduce:animate-none"
        />
      ))}
    </div>
  );
}

/**
 * A service plugin's panel (PL8-2, D3, A9): a sandboxed iframe served by the plugin and a message
 * bridge to this page. The frame has `sandbox="allow-scripts"` and nothing else, so its origin is
 * opaque; the host never trusts `event.origin`. On every frame `load` the old router is closed and
 * a new handshake starts (a fresh nonce, a transferred port), and all later traffic uses the port.
 * The panel reaches the theme, the project, its own height, in-app navigation and its plugin's
 * `panel-data` through the host as the viewer; no token, cookie or header is ever in a message.
 *
 * Iframe errors are invisible across origins, so a panel that never sends a valid request within
 * the timeout is shown as not reachable, with Retry.
 */
export function PluginPanel({
  plugin,
  title,
  url,
  api,
  onNavigate,
  onOpenSettings,
  createChannel = createHandshake,
  unreachableMs = PANEL_UNREACHABLE_MS,
  onReload = reloadPage,
}: PluginPanelProps) {
  const theme = useResolvedTheme();
  const [attempt, setAttempt] = useState(0);
  const [loaded, setLoaded] = useState(false);
  const [unreachable, setUnreachable] = useState(false);
  const [blocked, setBlocked] = useState(false);
  const [height, setHeight] = useState(DEFAULT_PANEL_HEIGHT);
  const frameRef = useRef<HTMLIFrameElement>(null);
  const routerRef = useRef<HostRouter | null>(null);
  const connectedRef = useRef(false);
  const themeRef = useRef(theme);
  const latest = useRef({ plugin, api, onNavigate, createChannel });
  const { host, path } = hostAndPath(url);

  useEffect(() => {
    latest.current = { plugin, api, onNavigate, createChannel };
  }, [plugin, api, onNavigate, createChannel]);

  // The theme: remembered for `theme.get` and pushed to the panel when it changes.
  useEffect(() => {
    themeRef.current = theme;
    routerRef.current?.push('theme', theme);
  }, [theme]);

  // The handshake: on every `load` of this frame. The cleanup closes the live router, so a retry,
  // the unreachable state and an unmount all drop the port.
  useEffect(() => {
    const frame = frameRef.current;
    if (frame === null) return undefined;
    let router: HostRouter | null = null;
    const onLoad = () => {
      router?.close();
      router = null;
      routerRef.current = null;
      setLoaded(true);
      const frameWindow = frame.contentWindow;
      if (frameWindow === null) return;
      const current = latest.current;
      const channel = current.createChannel(frameWindow);
      router = createHostRouter({
        port: channel.port,
        nonce: channel.nonce,
        handlers: createPanelHandlers({
          plugin: current.plugin,
          api: current.api,
          getTheme: () => themeRef.current,
          setHeight,
          navigate: (target) => {
            latest.current.onNavigate(target);
          },
          onRequest: () => {
            connectedRef.current = true;
          },
        }),
      });
      routerRef.current = router;
    };
    frame.addEventListener('load', onLoad);
    return () => {
      frame.removeEventListener('load', onLoad);
      router?.close();
      router = null;
      routerRef.current = null;
    };
  }, [attempt, unreachable, blocked]);

  // Blocked: the page's policy was loaded before this plugin's origin was allowed, so the browser
  // refuses the frame until the page reloads. The violation event is the only exact signal (D3).
  useEffect(() => {
    let origin: string;
    try {
      origin = new URL(url).origin;
    } catch {
      return undefined;
    }
    const onViolation = (event: Event) => {
      const { effectiveDirective, blockedURI } = event as Event & {
        effectiveDirective?: string;
        blockedURI?: string;
      };
      if (effectiveDirective !== 'frame-src' && effectiveDirective !== 'child-src') return;
      let blockedOrigin: string;
      try {
        blockedOrigin = new URL(blockedURI ?? '').origin;
      } catch {
        return;
      }
      if (blockedOrigin === origin) setBlocked(true);
    };
    document.addEventListener('securitypolicyviolation', onViolation);
    return () => {
      document.removeEventListener('securitypolicyviolation', onViolation);
    };
  }, [url]);

  // Not reachable: no valid request from the panel within the time, counted from the frame mount.
  useEffect(() => {
    if (blocked) return undefined;
    const timer = setTimeout(() => {
      if (!connectedRef.current) setUnreachable(true);
    }, unreachableMs);
    return () => {
      clearTimeout(timer);
    };
  }, [attempt, unreachableMs, blocked]);

  const retry = () => {
    connectedRef.current = false;
    setLoaded(false);
    setUnreachable(false);
    setAttempt((n) => n + 1);
  };

  return (
    <div className="max-w-[980px]">
      <div
        role="region"
        aria-label={`${title} (sandboxed plugin panel)`}
        className="overflow-hidden rounded-[9px] border border-line-2 bg-surface"
      >
        <div className="flex items-center gap-2 border-b border-line bg-sunken px-3 py-1.5 text-sm text-fg-3">
          <Lock aria-hidden="true" className="size-3.5" />
          <span>Hosted by {host} · sandboxed</span>
          <span className="flex-1" />
          <span className="font-mono">{path}</span>
        </div>
        <div className="relative">
          {blocked ? (
            <section className="mx-auto my-[70px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
              <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
                <Lock />
              </span>
              <h2 className="mt-1.5 text-lg font-semibold">Reload to open this panel</h2>
              <p className="text-md text-fg-2">
                {host} was added after this page loaded, so the browser keeps it blocked. Reload the
                page to open {title}.
              </p>
              <div className="mt-2.5 flex gap-2">
                <Button variant="primary" onClick={onReload}>
                  Reload
                </Button>
              </div>
            </section>
          ) : unreachable ? (
            <section className="mx-auto my-[70px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
              <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
                <TriangleAlert />
              </span>
              <h2 className="mt-1.5 text-lg font-semibold">{title} is not reachable</h2>
              <p className="text-md text-fg-2">
                {host} did not answer in time. The panel shows again when the service is back.
              </p>
              <div className="mt-2.5 flex gap-2">
                <Button onClick={retry}>Retry</Button>
                {onOpenSettings && (
                  <Button variant="ghost" onClick={onOpenSettings}>
                    Open plugin settings
                  </Button>
                )}
              </div>
            </section>
          ) : (
            <>
              <iframe
                key={attempt}
                ref={frameRef}
                title={title}
                src={url}
                sandbox="allow-scripts"
                referrerPolicy="no-referrer"
                allow=""
                style={{ height }}
                className={`block w-full border-0 bg-surface ${loaded ? '' : 'opacity-0'}`}
              />
              {!loaded && <Skeleton />}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
