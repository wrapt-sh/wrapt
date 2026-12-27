export type PageAfter = string | null;
type Lane = 'priority' | 'history';
interface Job {
  after: PageAfter;
  signal: AbortSignal;
  start: () => void;
  abort: () => void;
  done: boolean;
  lane?: Lane;
}
interface SubjectQueue {
  pages: PageAfter[];
  /**
   * Pages a notice promoted, with the time of the promotion. Every fetch of a promoted page runs in
   * the priority lane until the page's query data has been updated after the promotion
   * (`settled`): a fetch that is cancelled, or whose answer the data layer discards and sends
   * again (a moved read epoch), must not end it.
   */
  promoted: Map<PageAfter, number>;
  queued: Job[];
  priority?: Job | undefined;
  history?: Job | undefined;
  scheduled: boolean;
}

/** D22: every HTTP attempt, including retries and epoch re-sends, acquires one of two slots. */
export class CommentScheduler {
  private subjects = new Map<string, SubjectQueue>();
  constructor(
    private defer: (fn: () => void) => void = (fn) => {
      queueMicrotask(fn);
    },
    private now: () => number = () => Date.now(),
  ) {}

  private queue(subject: string): SubjectQueue {
    let queue = this.subjects.get(subject);
    if (!queue) {
      queue = { pages: [null], promoted: new Map(), queued: [], scheduled: false };
      this.subjects.set(subject, queue);
    }
    return queue;
  }

  /** The current cursor chain, including its as-yet unread last page. */
  setPages(subject: string, pages: readonly PageAfter[]): void {
    const queue = this.queue(subject);
    queue.pages = [...pages];
    for (const after of queue.promoted.keys()) {
      if (!queue.pages.includes(after)) queue.promoted.delete(after);
    }
    this.schedule(queue);
  }

  promote(subject: string, after: PageAfter): void {
    const queue = this.queue(subject);
    queue.promoted.set(after, this.now());
    this.schedule(queue);
  }

  /**
   * The page's query data was last updated at `dataUpdatedAt`: a promotion made before that is
   * done (the update came from a read sent after the notice that promoted the page).
   */
  settled(subject: string, after: PageAfter, dataUpdatedAt: number): void {
    const queue = this.subjects.get(subject);
    const promotedAt = queue?.promoted.get(after);
    if (queue && promotedAt !== undefined && promotedAt < dataUpdatedAt) {
      queue.promoted.delete(after);
    }
  }

  fetch<T>(
    subject: string,
    after: PageAfter,
    signal: AbortSignal,
    fetch: () => Promise<T>,
  ): Promise<T> {
    if (signal.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
    const queue = this.queue(subject);
    return new Promise<T>((resolve, reject) => {
      const finish = (settle: () => void) => {
        if (job.done) return;
        job.done = true;
        signal.removeEventListener('abort', job.abort);
        queue.queued = queue.queued.filter((q) => q !== job);
        if (job.lane && queue[job.lane] === job) queue[job.lane] = undefined;
        settle();
        this.schedule(queue);
      };
      const job: Job = {
        after,
        signal,
        done: false,
        abort: () => {
          finish(() => {
            reject(new DOMException('Aborted', 'AbortError'));
          });
        },
        start: () => {
          // Calling the transport synchronously preserves the selected lane's start order.
          try {
            void fetch().then(
              (value) => {
                finish(() => {
                  resolve(value);
                });
              },
              (error: unknown) => {
                finish(() => {
                  reject(error instanceof Error ? error : new Error(String(error)));
                });
              },
            );
          } catch (error) {
            finish(() => {
              reject(error instanceof Error ? error : new Error(String(error)));
            });
          }
        },
      };
      signal.addEventListener('abort', job.abort, { once: true });
      queue.queued.push(job);
      this.schedule(queue);
    });
  }

  private schedule(queue: SubjectQueue): void {
    if (queue.scheduled) return;
    queue.scheduled = true;
    // Invalidation enqueues pages in cache order. Batch the turn to select the tail first,
    // and let notify listeners promote a page even when the bridge registered before them.
    this.defer(() => {
      queue.scheduled = false;
      const index = (job: Job) => queue.pages.indexOf(job.after);
      const priority = (job: Job) =>
        queue.promoted.has(job.after) || index(job) < 0 || index(job) === queue.pages.length - 1;
      for (const lane of ['priority', 'history'] as const) {
        if (queue[lane]) continue;
        const candidates = queue.queued.filter(
          (job) => !job.done && priority(job) === (lane === 'priority'),
        );
        candidates.sort(
          (a, b) =>
            Number(queue.promoted.has(b.after)) - Number(queue.promoted.has(a.after)) ||
            index(b) - index(a),
        );
        const job = candidates[0];
        if (!job) continue;
        if (job.signal.aborted) {
          job.abort();
          continue;
        }
        queue.queued = queue.queued.filter((q) => q !== job);
        queue[lane] = job;
        job.lane = lane;
        job.start();
      }
    });
  }
}
