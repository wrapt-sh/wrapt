// An SDK streaming-input queue. Closing drops unsent input and wakes every reader.
export class InputQueue<T> implements AsyncIterable<T> {
  private values: T[] = [];
  private readers: ((result: IteratorResult<T>) => void)[] = [];
  private ended = false;

  push(value: T): void {
    if (this.ended) return;
    const reader = this.readers.shift();
    if (reader) reader({ done: false, value });
    else this.values.push(value);
  }

  close(): void {
    this.ended = true;
    this.values = [];
    for (const reader of this.readers.splice(0)) reader({ done: true, value: undefined });
  }

  [Symbol.asyncIterator](): AsyncIterator<T> {
    return { next: () => {
      if (this.ended) return Promise.resolve({ done: true, value: undefined });
      if (this.values.length > 0) return Promise.resolve({ done: false, value: this.values.shift()! });
      return new Promise(resolve => this.readers.push(resolve));
    } };
  }
}
