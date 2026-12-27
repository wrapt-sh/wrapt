/**
 * ULID idempotency keys (ADR-0004: `Idempotency-Key`, echoed by the server as `client_key`).
 * 48-bit millisecond time and 80 random bits in Crockford base32, monotonic: within one
 * millisecond (or when the clock goes backwards) the random part is incremented.
 */

const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
const RANDOM_BITS = 80n;
const RANDOM_MAX = (1n << RANDOM_BITS) - 1n;

/** Injectable sources, for tests. */
export interface IdempotencyKeyOptions {
  now?: () => number;
  /** Fills the given 10-byte array with random bytes. */
  random?: (bytes: Uint8Array<ArrayBuffer>) => void;
}

function encodeTime(ms: number): string {
  let out = '';
  let n = ms;
  for (let i = 0; i < 10; i += 1) {
    out = ALPHABET.charAt(n % 32) + out;
    n = Math.floor(n / 32);
  }
  return out;
}

function encodeRandom(value: bigint): string {
  let out = '';
  let n = value;
  for (let i = 0; i < 16; i += 1) {
    out = ALPHABET.charAt(Number(n & 31n)) + out;
    n >>= 5n;
  }
  return out;
}

/** Creates a key generator with its own monotonic state. */
export function createIdempotencyKeys(options: IdempotencyKeyOptions = {}): () => string {
  const now = options.now ?? (() => Date.now());
  const random =
    options.random ??
    ((bytes: Uint8Array<ArrayBuffer>) => {
      crypto.getRandomValues(bytes);
    });
  let lastTime = -1;
  let lastRandom = 0n;

  const fresh = (): bigint => {
    const bytes = new Uint8Array(10);
    random(bytes);
    let v = 0n;
    for (const b of bytes) v = (v << 8n) | BigInt(b);
    return v;
  };

  return () => {
    const t = now();
    if (t > lastTime) {
      lastTime = t;
      lastRandom = fresh();
    } else if (lastRandom === RANDOM_MAX) {
      lastTime += 1;
      lastRandom = fresh();
    } else {
      lastRandom += 1n;
    }
    return encodeTime(lastTime) + encodeRandom(lastRandom);
  };
}

/** A new idempotency key (a ULID). */
export const newIdempotencyKey: () => string = createIdempotencyKeys();
