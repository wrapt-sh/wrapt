/** Size limits of the wire format (ADR-0060, D2) and request splitting. */

export const MAX_MESSAGE_BYTES = 32_000;
export const MAX_SERVER_BATCH_BYTES = 512 * 1024;
export const MAX_BROWSER_REQUEST_BYTES = 60_000;
export const MAX_MESSAGES_PER_REQUEST = 2500;

const encoder = new TextEncoder();

/** UTF-8 byte length of a string. */
export function byteLength(s: string): number {
  return encoder.encode(s).length;
}

export interface SplitOptions {
  /** Maximum serialised request size in bytes. */
  maxBytes: number;
  /** Maximum messages per request. */
  maxCount: number;
  /** Bytes of the JSON envelope around the batch array (everything except the messages). */
  envelopeBytes: number;
}

export interface SplitResult<T> {
  requests: T[][];
  /** Messages that are above MAX_MESSAGE_BYTES or cannot fit an otherwise empty request. */
  dropped: T[];
}

/**
 * Splits messages, in order, into requests whose serialised size (`envelopeBytes` + messages +
 * the commas between them) stays within `maxBytes` and `maxCount`.
 */
export function splitIntoRequests<T>(messages: readonly T[], opts: SplitOptions): SplitResult<T> {
  const requests: T[][] = [];
  const dropped: T[] = [];
  let current: T[] = [];
  let size = opts.envelopeBytes;
  for (const m of messages) {
    const bytes = byteLength(JSON.stringify(m));
    if (bytes > MAX_MESSAGE_BYTES || opts.envelopeBytes + bytes > opts.maxBytes) {
      dropped.push(m);
      continue;
    }
    const added = bytes + (current.length > 0 ? 1 : 0);
    if (current.length > 0 && (current.length >= opts.maxCount || size + added > opts.maxBytes)) {
      requests.push(current);
      current = [];
      size = opts.envelopeBytes;
    }
    size += bytes + (current.length > 0 ? 1 : 0);
    current.push(m);
  }
  if (current.length > 0) requests.push(current);
  return { requests, dropped };
}
