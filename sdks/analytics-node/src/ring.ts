/** Fixed-capacity FIFO ring buffer; `push` on a full buffer evicts and returns the oldest. */
export class RingBuffer<T> {
  readonly #slots: (T | undefined)[];
  #head = 0;
  #size = 0;

  constructor(readonly capacity: number) {
    if (!Number.isInteger(capacity) || capacity < 1) throw new Error('capacity must be >= 1');
    this.#slots = new Array<T | undefined>(capacity);
  }

  get size(): number {
    return this.#size;
  }

  push(item: T): T | undefined {
    let evicted: T | undefined;
    if (this.#size === this.capacity) {
      evicted = this.#slots[this.#head];
      this.#slots[this.#head] = item;
      this.#head = (this.#head + 1) % this.capacity;
    } else {
      this.#slots[(this.#head + this.#size) % this.capacity] = item;
      this.#size++;
    }
    return evicted;
  }

  shift(): T | undefined {
    if (this.#size === 0) return undefined;
    const item = this.#slots[this.#head];
    this.#slots[this.#head] = undefined;
    this.#head = (this.#head + 1) % this.capacity;
    this.#size--;
    return item;
  }

  clear(): number {
    const n = this.#size;
    this.#slots.fill(undefined);
    this.#head = 0;
    this.#size = 0;
    return n;
  }
}
