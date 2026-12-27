import { compareKeys } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import { inlineToMarkdown } from '../portable/markdown.ts';
import type { CardFaceResolver } from '../model/search.ts';
import { framePages } from './pages.ts';

export interface BoardOutlineOptions {
  title: string;
  /**
   * What a Wrapt card may show (the permission-aware projection). Without it a card shows its
   * key only; a card the resolver marks unavailable shows neither key nor title.
   */
  cardFace?: CardFaceResolver | undefined;
}

const NO_FRAME_HEADING = 'Not in a frame';
const UNTITLED_BOARD = 'Untitled board';

function plain(text: string): string {
  return inlineToMarkdown([{ kind: 'text', text }]);
}

function firstLine(text: string): string {
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed !== '') return trimmed;
  }
  return '';
}

function dataString(item: BoardItem, key: string): string {
  const value = item.d[key];
  return typeof value === 'string' ? value : '';
}

/** The outline line of an item (without the `- `), or undefined when it has nothing to say. */
function lineOf(item: BoardItem, cardFace: CardFaceResolver | undefined): string | undefined {
  switch (item.t) {
    case 'sticky':
    case 'text':
    case 'shape': {
      const line = firstLine(item.text);
      return line === '' ? undefined : plain(line);
    }
    case 'card': {
      const line = firstLine(dataString(item, 'title')) || firstLine(item.text);
      return line === '' ? undefined : plain(line);
    }
    case 'ref_card': {
      const ref = dataString(item, 'ref').trim();
      if (cardFace) {
        const face = cardFace(item);
        if (!face.available) return 'Unavailable card';
        const title = firstLine(face.title);
        const chip = ref === '' ? '' : inlineToMarkdown([{ kind: 'ref', ref, label: '' }]);
        if (chip === '') return title === '' ? undefined : plain(title);
        return title === '' || title === ref ? chip : `${chip} ${plain(title)}`;
      }
      return ref === '' ? undefined : inlineToMarkdown([{ kind: 'ref', ref, label: '' }]);
    }
    case 'image': {
      const caption = firstLine(item.text);
      return caption === '' ? undefined : `Image: ${plain(caption)}`;
    }
    default:
      return undefined;
  }
}

function byPosition(a: BoardItem, b: BoardItem): number {
  return a.g[1] - b.g[1] || a.g[0] - b.g[0] || compareKeys(a.id, b.id);
}

function section(
  heading: string,
  members: readonly BoardItem[],
  cardFace: CardFaceResolver | undefined,
): string[] {
  const lines: string[] = [];
  for (const item of [...members].sort(byPosition)) {
    const line = lineOf(item, cardFace);
    if (line !== undefined) lines.push(`- ${line}`);
  }
  return lines.length === 0 ? [] : [`## ${heading}`, ...lines];
}

/**
 * The board as a Markdown outline: `# Title`, a `## <frame>` section per frame in presentation
 * order (frames outside the presentation follow), then `## Not in a frame`. Items are `- ` lines
 * in reading order (top to bottom, left to right); sections with no lines are left out.
 */
export function boardOutline(items: readonly BoardItem[], opts: BoardOutlineOptions): string {
  const byId = new Map(items.map((item) => [item.id, item]));
  const title = firstLine(opts.title);
  const blocks: string[][] = [[`# ${plain(title === '' ? UNTITLED_BOARD : title)}`]];
  const inFrame = new Set<string>();
  for (const page of framePages(items, { onlyPresented: false })) {
    const members: BoardItem[] = [];
    for (const id of page.ids) {
      inFrame.add(id);
      const item = byId.get(id);
      if (item && id !== page.frameId) members.push(item);
    }
    blocks.push(section(plain(page.title), members, opts.cardFace));
  }
  const loose = items.filter((item) => item.t !== 'frame' && !inFrame.has(item.id));
  blocks.push(section(NO_FRAME_HEADING, loose, opts.cardFace));
  return `${blocks
    .filter((lines) => lines.length > 0)
    .map((lines) => lines.join('\n'))
    .join('\n\n')}\n`;
}
