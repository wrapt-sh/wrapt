/** The colour slots of the design system (`--s1` … `--s6`, ADR-0022) used for people on screen. */
export const SLOT_COUNT = 6;

export type Slot = 's1' | 's2' | 's3' | 's4' | 's5' | 's6';

/** FNV-1a over the UTF-16 code units: small, stable, the same on every client. */
function hash(value: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < value.length; i += 1) {
    h ^= value.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h;
}

/** The slot of a person: derived from `user.id` alone, so every client picks the same one (D15). */
export function userSlot(userId: string): Slot {
  return `s${String((hash(userId) % SLOT_COUNT) + 1)}` as Slot;
}

/** What y-tiptap's cursor plugin substitutes for a user without a colour. */
const Y_TIPTAP_DEFAULT_COLOR = `#${(0xffa500).toString(16)}`;

const VALID_COLOR = /^#[0-9a-fA-F]{6}$/;

export const isValidUserColor = (color: unknown): color is string =>
  typeof color === 'string' && VALID_COLOR.test(color);

type AwarenessUser = Record<string, unknown>;

function identity(user: AwarenessUser): { slot: Slot; color: string | null; name: string } {
  const id = typeof user['id'] === 'string' ? user['id'] : '';
  const name = typeof user['name'] === 'string' ? user['name'] : id;
  // CollaborationCaret passes `transparent` when the awareness colour is invalid, and y-tiptap's
  // cursor plugin fills in its default orange when there is none; both mean "no host colour".
  const given = user['color'];
  const color =
    isValidUserColor(given) && given.toLowerCase() !== Y_TIPTAP_DEFAULT_COLOR ? given : null;
  return { slot: userSlot(id !== '' ? id : name), color, name };
}

/**
 * The remote caret: a bar in the person's colour with their name above. The colour is the theme
 * token of their slot, so it follows the light and dark themes; a valid `color` from the host wins.
 */
export function renderCaret(user: AwarenessUser): HTMLElement {
  const { slot, color, name } = identity(user);
  const paint = color ?? `var(--${slot})`;
  const caret = document.createElement('span');
  caret.className = 'wrapt-caret';
  caret.dataset['slot'] = slot;
  caret.style.setProperty('border-color', paint);

  const label = document.createElement('span');
  label.className = 'wrapt-caret__label';
  label.style.setProperty('background-color', paint);
  label.append(document.createTextNode(name));

  // Word joiners keep the caret from collapsing and from breaking lines, like y-tiptap's own.
  caret.append(document.createTextNode('⁠'), label, document.createTextNode('⁠'));
  return caret;
}

/** The remote selection: the slot and the colour as a custom property the stylesheet tints. */
export function renderSelection(user: AwarenessUser): {
  class: string;
  'data-slot': string;
  style: string;
} {
  const { slot, color } = identity(user);
  return {
    class: 'wrapt-selection',
    'data-slot': slot,
    style: `--collab-slot: ${color ?? `var(--${slot})`}`,
  };
}
