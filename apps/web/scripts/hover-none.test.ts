import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

/* Row actions that appear on hover stay visible where there is no hover (OS3e, touch). */
const FILES = [
  'src/modules/tasks/components/RemoveLink.tsx',
  'src/modules/notes/components/PageMeta.tsx',
  'src/modules/notes/components/RowMenuButton.tsx',
  'src/modules/boards/components/list/BoardCard.tsx',
  'src/modules/boards/components/list/MoveToFolder.tsx',
  'src/modules/meetings/components/TranscriptTab.tsx',
  'src/shell/inbox/InboxRow.tsx',
  '../../packages/ui/src/components/kanban.tsx',
];

describe('hover-only actions on touch screens', () => {
  it.each(FILES)('%s shows hover-revealed controls under (hover: none)', (file) => {
    const source = readFileSync(new URL(`../${file}`, import.meta.url), 'utf8');
    expect(source).toContain('opacity-0 [@media(hover:none)]:opacity-100');
  });
});
