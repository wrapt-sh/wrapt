import type { CardFaceResolver } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { exportBoardMarkdown } from './export-markdown';
import { boardItem, itemId } from './test-support';

async function read(blob: Blob): Promise<string> {
  return new TextDecoder().decode(await blob.arrayBuffer());
}

describe('Markdown outline export (BD7b C2)', () => {
  const items = [
    boardItem({
      t: 'frame',
      id: itemId(1),
      g: [0, 0, 400, 300, 0, null],
      d: { title: 'Plan' },
      pr: 'a1',
    }),
    boardItem({
      t: 'sticky',
      id: itemId(2),
      g: [10, 10, 100, 100, 0, itemId(1)],
      text: 'Ship it',
    }),
    boardItem({
      t: 'ref_card',
      id: itemId(3),
      g: [10, 150, 200, 60, 0, itemId(1)],
      d: { ref: 'T-12', title: 'Stored secret title' },
    }),
  ];

  it('writes the outline with the title as heading', async () => {
    const face: CardFaceResolver = () => ({ available: true, title: 'Fix login' });
    const blob = exportBoardMarkdown(items, { title: 'Roadmap', cardFace: face });
    expect(blob.type).toContain('text/markdown');
    expect(await read(blob)).toBe('# Roadmap\n\n## Plan\n- Ship it\n- [[T-12]] Fix login\n');
  });

  it('never shows a card the viewer may not read', async () => {
    const face: CardFaceResolver = () => ({ available: false, title: '' });
    const out = await read(exportBoardMarkdown(items, { title: 'Roadmap', cardFace: face }));
    expect(out).toContain('- Unavailable card');
    expect(out).not.toContain('T-12');
    expect(out).not.toContain('Stored secret title');
  });

  it('treats a card as unavailable when no resolver was installed', async () => {
    const out = await read(exportBoardMarkdown(items, { title: 'Roadmap' }));
    expect(out).toContain('- Unavailable card');
    expect(out).not.toContain('Stored secret title');
  });
});
