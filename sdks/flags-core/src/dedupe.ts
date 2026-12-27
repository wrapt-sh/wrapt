/** Bounded de-duplication set with a TTL: insertion order is the LRU order. */
export class DedupeSet {
  private readonly seen = new Map<string, number>();
  constructor(
    private readonly max: number,
    private readonly ttlMs: number,
    private readonly now: () => number,
  ) {}

  /** Returns true when the key was already seen (and is not expired); otherwise remembers it. */
  check(key: string): boolean {
    const t = this.now();
    const expires = this.seen.get(key);
    if (expires !== undefined && expires > t) {
      // Refresh recency, keep the original expiry.
      this.seen.delete(key);
      this.seen.set(key, expires);
      return true;
    }
    this.seen.delete(key);
    this.seen.set(key, t + this.ttlMs);
    while (this.seen.size > this.max) {
      const oldest = this.seen.keys().next();
      if (oldest.done) break;
      this.seen.delete(oldest.value);
    }
    return false;
  }

  get size(): number {
    return this.seen.size;
  }
}
