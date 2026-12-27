import { normalizeCells, readTags } from './item-data.ts';
import type { BoardItem } from './types.ts';

/*
 * Find on board (BD4 T8, plan G2).
 *
 * Signatures (consumed by the find bar and by group C):
 *
 *   interface CardFace { available: boolean; title: string }
 *   type CardFaceResolver = (item: BoardItem) => CardFace
 *   interface SearchHit { id: string; snippet: string }
 *   searchItems(items: readonly BoardItem[], query: string, cardFace?: CardFaceResolver): SearchHit[]
 *
 * `CardFace` is the permission-aware card display projection. The web
 * function `cardDisplay(item, resolved)` (canvas/cards/card-display.ts, group C) returns exactly
 * this shape: `available: false` for a denied or unresolved entity (the DOM card then shows
 * "Unavailable"), otherwise the live `title`. A `ref_card` is searched ONLY through `cardFace`:
 * without a resolver, or when `available` is false, it is never matched, so a denied card's title
 * and key cannot leak through find. Other item types never read `cardFace`.
 *
 * Hits keep the order of `items` (callers pass `store.sortedItems()`, so the order is stable and
 * follows the stack), one hit per item, from the first field that matches: text, `d.title`,
 * `d.ref`, connector label, `d.name` (files), `d.url` (embeds), table cells and tags.
 * An empty (or blank) query returns no hits.
 */

export interface CardFace {
  available: boolean;
  title: string;
}

export type CardFaceResolver = (item: BoardItem) => CardFace;

export interface SearchHit {
  id: string;
  snippet: string;
}

const SNIPPET_CONTEXT = 24;

function collapse(text: string): string {
  return text.replace(/\s+/g, ' ').trim();
}

/** The text around the first match, with an ellipsis where it was cut. */
function snippetAround(text: string, at: number, length: number): string {
  const start = Math.max(0, at - SNIPPET_CONTEXT);
  const end = Math.min(text.length, at + length + SNIPPET_CONTEXT);
  return (start > 0 ? '…' : '') + text.slice(start, end) + (end < text.length ? '…' : '');
}

function candidates(item: BoardItem, cardFace: CardFaceResolver | undefined): string[] {
  if (item.t === 'ref_card') {
    if (!cardFace) return [];
    const face = cardFace(item);
    if (!face.available) return [];
    const ref = item.d['ref'];
    return [face.title, typeof ref === 'string' ? ref : ''];
  }
  const fields: unknown[] = [
    item.text,
    item.d['title'],
    item.d['ref'],
    item.c?.['lb'],
    item.d['name'],
    item.d['url'],
  ];
  if (item.t === 'table') fields.push(...normalizeCells(item.d['cells']).flat());
  fields.push(...readTags(item.d));
  return fields.filter((value): value is string => typeof value === 'string');
}

/** Case-insensitive plain-text search of the live document; see the header for the contract. */
export function searchItems(
  items: readonly BoardItem[],
  query: string,
  cardFace?: CardFaceResolver,
): SearchHit[] {
  const needle = collapse(query).toLowerCase();
  if (needle === '') return [];
  const hits: SearchHit[] = [];
  for (const item of items) {
    for (const field of candidates(item, cardFace)) {
      const text = collapse(field);
      const at = text.toLowerCase().indexOf(needle);
      if (at >= 0) {
        hits.push({ id: item.id, snippet: snippetAround(text, at, needle.length) });
        break;
      }
    }
  }
  return hits;
}
