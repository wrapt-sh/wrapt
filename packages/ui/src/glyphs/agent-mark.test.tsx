import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { AGENT_VALUES, AgentMark } from './agent-mark';
import { CLAUDE_PATH } from './agent-logos/claude';
import { CODEX_GLYPH_PATH, CODEX_PLATE_PATH } from './agent-logos/codex';
import { OPENCODE_PATH } from './agent-logos/opencode';

const LABEL = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
  loop: 'Loop',
} as const;
/** A colour literal: `#fff`, `#d97757`, `#3941ffcc`. */
const HEX = /#[0-9a-f]{3,8}\b/i;

describe('AgentMark', () => {
  it.each(AGENT_VALUES)('%s is a named image with a title', (agent) => {
    const { container } = render(<AgentMark agent={agent} label={LABEL[agent]} />);
    expect(screen.getByRole('img', { name: LABEL[agent] })).toBeInTheDocument();
    expect(container.querySelector('title')?.textContent).toBe(LABEL[agent]);
  });

  it("draws Claude Code's logo (Lobe Icons) in --agent-claude, with no letters", () => {
    const { container } = render(<AgentMark agent="claude" label="Claude Code" />);
    const svg = screen.getByRole('img', { name: 'Claude Code' });
    expect(svg).toHaveAttribute('data-agent', 'claude');
    expect(svg).toHaveAttribute('viewBox', '0 0 24 24');
    const paths = [...container.querySelectorAll('path')];
    expect(paths.map((p) => p.getAttribute('d'))).toEqual([CLAUDE_PATH]);
    expect(paths[0]).toHaveClass('fill-agent-claude');
    expect(container.querySelector('text')).toBeNull();
  });

  it("draws Codex's logo: the plate in --agent-codex-plate and the glyph in a three-stop token gradient", () => {
    const { container } = render(<AgentMark agent="codex" label="Codex" />);
    const svg = screen.getByRole('img', { name: 'Codex' });
    expect(svg).toHaveAttribute('data-agent', 'codex');
    const [plate, glyph] = [...container.querySelectorAll('path')];
    expect(plate?.getAttribute('d')).toBe(CODEX_PLATE_PATH);
    expect(plate).toHaveClass('fill-agent-codex-plate');
    expect(glyph?.getAttribute('d')).toBe(CODEX_GLYPH_PATH);
    const gradient = container.querySelector('linearGradient');
    expect(gradient).not.toBeNull();
    expect(glyph).toHaveAttribute('fill', `url(#${gradient?.id ?? ''})`);
    const stops = [...container.querySelectorAll('stop')].map((s) => s.style.stopColor);
    expect(stops).toEqual(['var(--agent-codex-1)', 'var(--agent-codex-2)', 'var(--agent-codex-3)']);
    expect(container.querySelector('text')).toBeNull();
  });

  it('gives each Codex mark its own gradient, so one hidden mark cannot blank the others', () => {
    const { container } = render(
      <>
        <AgentMark agent="codex" label="Codex" />
        <AgentMark agent="codex" label="Codex" />
      </>,
    );
    const ids = [...container.querySelectorAll('linearGradient')].map((g) => g.id);
    expect(ids).toHaveLength(2);
    expect(new Set(ids).size).toBe(2);
  });

  it('keeps the loop drawing for loop', () => {
    const { container } = render(<AgentMark agent="loop" label="Loop" />);
    expect(screen.getByRole('img', { name: 'Loop' })).toHaveAttribute('data-agent', 'loop');
    expect(container.querySelector('text')).toBeNull();
    expect(container.querySelectorAll('path')).toHaveLength(2);
  });

  it("draws OpenCode's logo (Lobe Icons) in the text colour, as the mockup's monochrome logos", () => {
    const { container } = render(<AgentMark agent="opencode" label="OpenCode" />);
    const svg = screen.getByRole('img', { name: 'OpenCode' });
    expect(svg).toHaveAttribute('data-agent', 'opencode');
    expect(svg).toHaveAttribute('viewBox', '0 0 24 24');
    const paths = [...container.querySelectorAll('path')];
    expect(paths.map((p) => p.getAttribute('d'))).toEqual([OPENCODE_PATH]);
    expect(paths[0]).toHaveClass('fill-fg');
    expect(paths[0]).toHaveAttribute('fill-rule', 'evenodd');
    expect(container.querySelector('text')).toBeNull();
  });

  it('draws any other id as the fallback: a neutral rounded square with the first letter of the label', () => {
    const { container } = render(<AgentMark agent="goose" label="Goose" />);
    const svg = screen.getByRole('img', { name: 'Goose' });
    expect(svg).toHaveAttribute('data-agent', 'fallback');
    expect(container.querySelector('text')?.textContent).toBe('G');
    expect(container.querySelector('rect')).toHaveClass('fill-sunken');
    expect(container.querySelector('path')).toBeNull();
  });

  it('upper-cases the fallback letter and skips leading spaces', () => {
    const { container } = render(<AgentMark agent="pi" label="  pi agent" />);
    expect(container.querySelector('text')?.textContent).toBe('P');
  });

  it('writes no colour literal: every colour comes from a token (ADR-0022)', () => {
    const { container } = render(
      <>
        {AGENT_VALUES.map((agent) => (
          <AgentMark key={agent} agent={agent} label={LABEL[agent]} />
        ))}
        <AgentMark agent="goose" label="Goose" />
        <AgentMark agent="codex" label="Codex chip" size="chip" />
      </>,
    );
    expect(container.innerHTML).not.toMatch(HEX);
  });

  it('is 24 px by default, 18 px for sm and 20 px for the round chip of avatar stacks (mockup .agent-mark)', () => {
    render(
      <>
        <AgentMark agent="claude" label="Default" />
        <AgentMark agent="claude" label="Small" size="sm" />
        <AgentMark agent="claude" label="Chip" size="chip" />
      </>,
    );
    expect(screen.getByRole('img', { name: 'Default' })).toHaveAttribute('width', '24');
    expect(screen.getByRole('img', { name: 'Small' })).toHaveAttribute('width', '18');
    expect(screen.getByRole('img', { name: 'Small' })).toHaveAttribute('height', '18');
    expect(screen.getByRole('img', { name: 'Chip' })).toHaveAttribute('width', '20');
  });

  it('draws the chip as a round --sunken plate with a --surface ring and the mark inset by 3 px', () => {
    const { container } = render(<AgentMark agent="claude" label="Chip" size="chip" />);
    const chip = screen.getByRole('img', { name: 'Chip' });
    expect(chip).toHaveClass('rounded-full', 'ring-2', 'ring-surface');
    expect(container.querySelector('circle')).toHaveClass('fill-sunken');
    const inner = chip.querySelector('svg');
    expect(inner).toHaveAttribute('x', '3');
    expect(inner).toHaveAttribute('width', '14');
    expect(inner?.querySelector('path')?.getAttribute('d')).toBe(CLAUDE_PATH);
    expect(chip.querySelector('rect')).toBeNull();
  });

  it("keeps Codex's 1 px --line edge around its plate inside the chip (mockup .agent-mark.codex svg)", () => {
    render(<AgentMark agent="codex" label="Codex chip" size="chip" />);
    const chip = screen.getByRole('img', { name: 'Codex chip' });
    const edge = chip.querySelector(':scope > rect');
    expect(edge).toHaveClass('fill-none', 'stroke-line');
    // Just outside the 14 px plate at (3, 3), as a 1 px box-shadow would draw it.
    expect(edge).toHaveAttribute('x', '2.5');
    expect(edge).toHaveAttribute('width', '15');
    expect(edge).toHaveAttribute('stroke-width', '1');
  });

  it('requires a label', () => {
    // @ts-expect-error label is required
    render(<AgentMark agent="claude" />);
  });
});
