/** A source of numbers in [0, 1), such as a seeded PRNG. */
export type Rng = () => number;

export const ID_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-';
export const ITEM_ID_LENGTH = 12;

const ID_PATTERN = /^[A-Za-z0-9_-]{12}$/;

function randomIndex(rng: Rng | undefined): number {
  if (rng) return Math.min(ID_ALPHABET.length - 1, Math.floor(rng() * ID_ALPHABET.length));
  const bytes = new Uint8Array(1);
  globalThis.crypto.getRandomValues(bytes);
  return (bytes[0] ?? 0) % ID_ALPHABET.length;
}

/** A client-generated item id: 12 characters from `[A-Za-z0-9_-]` (ADR-0101). */
export function newItemId(rng?: Rng): string {
  let id = '';
  for (let n = 0; n < ITEM_ID_LENGTH; n += 1) id += ID_ALPHABET.charAt(randomIndex(rng));
  return id;
}

export function isValidItemId(value: unknown): value is string {
  return typeof value === 'string' && ID_PATTERN.test(value);
}
