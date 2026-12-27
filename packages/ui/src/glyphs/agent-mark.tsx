import { useId, type ComponentProps, type ReactNode } from 'react';
import { cn } from '../lib/cn';
import { CLAUDE_PATH } from './agent-logos/claude';
import { CODEX_GLYPH_PATH, CODEX_GRADIENT, CODEX_PLATE_PATH } from './agent-logos/codex';
import { OPENCODE_PATH } from './agent-logos/opencode';

/** The agents with a drawing of their own. Any other id draws the fallback mark. */
export const AGENT_VALUES = ['claude', 'codex', 'opencode', 'loop'] as const;
export type KnownAgent = (typeof AGENT_VALUES)[number];
/** An agent id: a known one, or any other (Pi, Goose, ...), which draws the fallback mark. */
export type Agent = KnownAgent | (string & {});
/** `md` 24 px, `sm` 18 px (conversation header and rows), `chip` the 20 px round chip of avatar stacks. */
export type AgentMarkSize = 'sm' | 'md' | 'chip';

/** Mockup `.agent-mark`: 24 px; 18 px in `.convo-h`, `.row` and `.linkrow`; 20 px in `.avs`. */
const PX: Record<AgentMarkSize, number> = { sm: 18, md: 24, chip: 20 };
/** The chip's padding (`.avs .agent-mark { padding: 3px }`): the mark inside is 14 px. */
const CHIP_INSET = 3;
/** The plate's corner radius as a share of its side (`.agent-mark.codex svg { border-radius: 22% }`). */
const EDGE_RADIUS = 0.22;
/** The loop drawing, a 24-unit icon drawn at 7/12 of the mark (14 px in a 24 px mark). */
const LOOP_PATHS = [
  'M4 12a8 8 0 0 1 13.7-5.6L20 8.5M20 3.5v5h-5',
  'M20 12a8 8 0 0 1-13.7 5.6L4 15.5M4 20.5v-5h5',
];

interface Drawing {
  kind: KnownAgent | 'fallback';
  viewBox: string;
  body: ReactNode;
  /**
   * Codex's plate edge, a 1 px `--line` ring just outside the plate (mockup `.agent-mark.codex svg`):
   * a CSS ring on the outer svg, and in the chip, whose nested svg takes no CSS ring, a stroked rect.
   */
  edge?: boolean;
}

/** A rounded square of `px` (1 unit per pixel); `rx` as a CSS property so the radius is a token. */
function square(px: number, className: string, inset = 0) {
  return (
    <rect
      x={inset}
      y={inset}
      width={px - 2 * inset}
      height={px - 2 * inset}
      style={{ rx: px >= 20 ? 'var(--r-sm)' : 'var(--r-xs)' }}
      className={className}
    />
  );
}

function drawing(agent: string, label: string, px: number, gradientId: string): Drawing {
  if (agent === 'claude') {
    return {
      kind: 'claude',
      viewBox: '0 0 24 24',
      body: <path d={CLAUDE_PATH} className="fill-agent-claude" />,
    };
  }
  if (agent === 'codex') {
    return {
      kind: 'codex',
      viewBox: '0 0 24 24',
      edge: true,
      body: (
        <>
          <defs>
            <linearGradient id={gradientId} gradientUnits="userSpaceOnUse" {...CODEX_GRADIENT}>
              <stop offset="0" style={{ stopColor: 'var(--agent-codex-1)' }} />
              <stop offset="0.5" style={{ stopColor: 'var(--agent-codex-2)' }} />
              <stop offset="1" style={{ stopColor: 'var(--agent-codex-3)' }} />
            </linearGradient>
          </defs>
          <path d={CODEX_PLATE_PATH} className="fill-agent-codex-plate" />
          <path d={CODEX_GLYPH_PATH} fill={`url(#${gradientId})`} />
        </>
      ),
    };
  }
  if (agent === 'opencode') {
    // Monochrome, so it takes the text colour (mockup `.agent-mark { color: var(--fg) }`).
    return {
      kind: 'opencode',
      viewBox: '0 0 24 24',
      body: <path d={OPENCODE_PATH} fillRule="evenodd" className="fill-fg" />,
    };
  }
  const box = `0 0 ${String(px)} ${String(px)}`;
  if (agent === 'loop') {
    const icon = (px * 7) / 12;
    const offset = (px - icon) / 2;
    return {
      kind: 'loop',
      viewBox: box,
      body: (
        <>
          {square(px, 'fill-fg')}
          <g
            transform={`translate(${String(offset)} ${String(offset)}) scale(${String(icon / 24)})`}
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            className="fill-none stroke-bg"
          >
            {LOOP_PATHS.map((d) => (
              <path key={d} d={d} />
            ))}
          </g>
        </>
      ),
    };
  }
  // Any other agent: a neutral square with the label's first letter, until OS5b's generic mark.
  const letter = Array.from(label.trim())[0]?.toUpperCase() ?? '';
  return {
    kind: 'fallback',
    viewBox: box,
    body: (
      <>
        {square(px, 'fill-sunken stroke-line', 0.5)}
        <text
          x={px / 2}
          y={px / 2}
          textAnchor="middle"
          dominantBaseline="central"
          fontSize={px / 2}
          className="fill-fg-2 font-mono font-semibold"
        >
          {letter}
        </text>
      </>
    ),
  };
}

export interface AgentMarkProps extends Omit<ComponentProps<'svg'>, 'children'> {
  /** The agent id: `claude`, `codex`, `opencode`, `loop`, or any other, which draws the fallback mark. */
  agent: Agent;
  /** The accessible name, the agent's label, for example "Claude Code". Required. */
  label: string;
  size?: AgentMarkSize;
}

/**
 * The mark of an agent (threads-composer D4): Claude Code's, Codex's and OpenCode's own logos (Lobe
 * Icons, MIT, `agent-logos/`), the loop drawing for Loops, and for any other id a neutral rounded square
 * with the first letter of the label. Every colour is a token.
 */
export function AgentMark({ agent, label, size = 'md', className, ...props }: AgentMarkProps) {
  const gradientId = useId();
  const px = PX[size];
  const chip = size === 'chip';
  const inner = chip ? px - 2 * CHIP_INSET : px;
  const d = drawing(agent, label, inner, gradientId);
  return (
    <svg
      data-slot="agent-mark"
      data-agent={d.kind}
      role="img"
      aria-label={label}
      width={px}
      height={px}
      viewBox={chip ? `0 0 ${String(px)} ${String(px)}` : d.viewBox}
      className={cn(
        'shrink-0',
        chip && 'rounded-full ring-2 ring-surface',
        !chip && d.edge && 'rounded-[22%] ring-1 ring-line',
        className,
      )}
      {...props}
    >
      <title>{label}</title>
      {chip ? (
        <>
          <circle cx={px / 2} cy={px / 2} r={px / 2} className="fill-sunken" />
          <svg x={CHIP_INSET} y={CHIP_INSET} width={inner} height={inner} viewBox={d.viewBox}>
            {d.body}
          </svg>
          {d.edge && (
            <rect
              x={CHIP_INSET - 0.5}
              y={CHIP_INSET - 0.5}
              width={inner + 1}
              height={inner + 1}
              rx={inner * EDGE_RADIUS + 0.5}
              strokeWidth={1}
              className="fill-none stroke-line"
            />
          )}
        </>
      ) : (
        d.body
      )}
    </svg>
  );
}
