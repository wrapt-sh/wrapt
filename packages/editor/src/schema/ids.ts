import { Extension } from '@tiptap/core';

/** Block types that carry an `id` attribute (plan 4.2, D11). Cells, rows and details parts do not. */
export const BLOCK_ID_TYPES = [
  'paragraph',
  'heading',
  'blockquote',
  'bulletList',
  'orderedList',
  'listItem',
  'taskList',
  'taskItem',
  'codeBlock',
  'horizontalRule',
  'table',
  'details',
  'callout',
  'entityCard',
  'childPage',
  'harnessImage',
  'harnessFile',
] as const;

const ALPHABET = '0123456789abcdefghijklmnopqrstuvwxyz';
// Largest multiple of 36 below 256: bytes at or above it are discarded so every symbol is equally likely.
const LIMIT = 252;

/** A block id: 10 characters of `[0-9a-z]` from `crypto.getRandomValues` (ADR-0008 fragment grammar). */
export function generateID(): string {
  let id = '';
  const bytes = new Uint8Array(16);
  while (id.length < 10) {
    crypto.getRandomValues(bytes);
    for (const byte of bytes) {
      if (byte < LIMIT && id.length < 10) id += ALPHABET.charAt(byte % 36);
    }
  }
  return id;
}

/**
 * The global `id` attribute (default null, rendered `data-id`) on every block type, in every
 * preset. The UniqueID plugin that fills it is added by the collab chunk (note preset only).
 */
export const BlockId = Extension.create({
  name: 'blockId',
  addGlobalAttributes() {
    return [
      {
        types: [...BLOCK_ID_TYPES],
        attributes: {
          id: {
            default: null,
            parseHTML: (element) => element.getAttribute('data-id'),
            renderHTML: (attributes) =>
              typeof attributes['id'] === 'string' ? { 'data-id': attributes['id'] } : {},
          },
        },
      },
    ];
  },
});
