// Loaded only after <Console> mounts. Importing ./console never evaluates xterm or allocates GL.
import { Terminal, type ITheme } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { WebglAddon } from '@xterm/addon-webgl';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { SearchAddon } from '@xterm/addon-search';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { SerializeAddon } from '@xterm/addon-serialize';

export interface TerminalCallbacks {
  onInput: (data: string | Uint8Array) => void;
  onLink: (url: string) => void;
  onLinkHover: (url: string | undefined) => void;
  screenReaderMode: boolean;
}
export interface TerminalSession {
  readonly terminal: Terminal;
  readonly search: SearchAddon;
  readonly serialize: SerializeAddon;
  write: (data: Uint8Array) => void;
  paste: (text: string) => void;
  fit: () => { cols: number; rows: number };
  focus: () => void;
  setInputEnabled: (enabled: boolean) => void;
  setScreenReaderMode: (enabled: boolean) => void;
  dispose: () => void;
}

const ANSI = [
  'black',
  'red',
  'green',
  'yellow',
  'blue',
  'magenta',
  'cyan',
  'white',
  'brightBlack',
  'brightRed',
  'brightGreen',
  'brightYellow',
  'brightBlue',
  'brightMagenta',
  'brightCyan',
  'brightWhite',
] as const;

/** Resolve CSS variables where this console is mounted, including the selected app theme. */
function terminalTheme(element: HTMLElement): ITheme {
  const style = getComputedStyle(element);
  const token = (name: string) => style.getPropertyValue(name).trim();
  const theme: ITheme = {};
  for (const name of ANSI) {
    const value = token(
      `--ansi-${name.replace(/[A-Z]/gu, (letter) => `-${letter.toLowerCase()}`)}`,
    );
    if (value) theme[name] = value;
  }
  const background = token('--term-bg');
  const foreground = token('--term-fg');
  if (background) theme.background = background;
  if (foreground) {
    theme.foreground = foreground;
    theme.cursor = foreground;
  }
  return theme;
}

/** Mount one xterm with the ADR-0024 addons and security handlers. */
export function mountTerminal(element: HTMLElement, callbacks: TerminalCallbacks): TerminalSession {
  const font = getComputedStyle(element).getPropertyValue('--mono').trim();
  const terminal = new Terminal({
    scrollback: 5000,
    fontSize: 12,
    lineHeight: 1.6,
    ...(font ? { fontFamily: font } : {}),
    theme: terminalTheme(element),
    screenReaderMode: callbacks.screenReaderMode,
    disableStdin: true,
    allowProposedApi: true,
    linkHandler: {
      activate: (_event, url) => {
        callbacks.onLink(url);
      },
      hover: (_event, url) => {
        callbacks.onLinkHover(url);
      },
      leave: () => {
        callbacks.onLinkHover(undefined);
      },
      allowNonHttpProtocols: false,
    },
  });
  const fit = new FitAddon();
  const search = new SearchAddon();
  const serialize = new SerializeAddon();
  const unicode = new Unicode11Addon();
  // Registered before output is accepted. No clipboard addon is loaded: reads and writes die here.
  const osc52 = terminal.parser.registerOscHandler(52, () => true);
  terminal.loadAddon(fit);
  terminal.loadAddon(
    new WebLinksAddon(
      (_event, url) => {
        callbacks.onLink(url);
      },
      {
        hover: (_event, url) => {
          callbacks.onLinkHover(url);
        },
        leave: () => {
          callbacks.onLinkHover(undefined);
        },
      },
    ),
  );
  terminal.loadAddon(search);
  terminal.loadAddon(unicode);
  terminal.loadAddon(serialize);
  terminal.unicode.activeVersion = '11';
  // FitAddon measures its immediate parent. Keep the mockup's padding on the outer box.
  const viewport = document.createElement('div');
  viewport.className = 'wrapt-console-viewport';
  element.append(viewport);
  terminal.open(viewport);
  terminal.textarea?.setAttribute('aria-label', 'Console input');
  const input = terminal.onData(callbacks.onInput);
  const binary = terminal.onBinary((data) => {
    callbacks.onInput(Uint8Array.from(data, (character) => character.charCodeAt(0)));
  });

  let webgl: WebglAddon | undefined;
  let contextLoss: { dispose: () => void } | undefined;
  const fallback = (event?: Event) => {
    event?.preventDefault();
    contextLoss?.dispose();
    contextLoss = undefined;
    const addon = webgl;
    webgl = undefined;
    addon?.dispose();
  };
  try {
    webgl = new WebglAddon();
    contextLoss = webgl.onContextLoss(() => {
      fallback();
    });
    terminal.loadAddon(webgl);
  } catch {
    fallback();
  }
  element.addEventListener('webglcontextlost', fallback, true);

  const themeChanged = () => {
    terminal.options.theme = terminalTheme(element);
  };
  const themeObserver = new MutationObserver(themeChanged);
  // Themes can be scoped to an ancestor (e.g. story previews), not only the document root.
  for (let ancestor: HTMLElement | null = element; ancestor; ancestor = ancestor.parentElement) {
    themeObserver.observe(ancestor, {
      attributes: true,
      attributeFilter: ['data-theme', 'class', 'style'],
    });
  }
  const media = window.matchMedia('(prefers-color-scheme: dark)');
  media.addEventListener('change', themeChanged);
  const measurement = document.createElement('canvas').getContext('2d');
  return {
    terminal,
    search,
    serialize,
    write: (data) => {
      terminal.write(data);
    },
    paste: (text) => {
      terminal.paste(text);
    },
    focus: () => {
      terminal.focus();
    },
    fit: () => {
      // xterm multiplies the measured glyph box, rather than fontSize, by lineHeight.
      // Translate the mockup's CSS 12px/1.6 to that unit so its rendered rows also match.
      if (measurement) {
        measurement.font = `${String(terminal.options.fontSize)}px ${terminal.options.fontFamily ?? font}`;
        const metrics = measurement.measureText('W');
        const dpr = window.devicePixelRatio;
        const glyphHeight = Math.ceil(
          (metrics.fontBoundingBoxAscent + metrics.fontBoundingBoxDescent) * dpr,
        );
        const cssLineHeight = parseFloat(getComputedStyle(element).lineHeight);
        const lineHeight = (cssLineHeight * dpr) / glyphHeight;
        if (
          Number.isFinite(lineHeight) &&
          lineHeight >= 1 &&
          lineHeight !== terminal.options.lineHeight
        ) {
          terminal.options.lineHeight = lineHeight;
        }
      }
      fit.fit();
      return { cols: terminal.cols, rows: terminal.rows };
    },
    setInputEnabled: (enabled) => {
      terminal.options.disableStdin = !enabled;
    },
    setScreenReaderMode: (enabled) => {
      terminal.options.screenReaderMode = enabled;
    },
    dispose: () => {
      element.removeEventListener('webglcontextlost', fallback, true);
      themeObserver.disconnect();
      media.removeEventListener('change', themeChanged);
      fallback();
      input.dispose();
      binary.dispose();
      osc52.dispose();
      // xterm owns every successfully loaded addon and releases them on dispose.
      terminal.dispose();
      viewport.remove();
    },
  };
}
