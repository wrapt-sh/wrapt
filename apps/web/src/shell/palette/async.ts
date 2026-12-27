/**
 * The one helper behind every asynchronous palette provider (exact ref, recent re-resolution,
 * entities; plan 4.8). Each `run` starts a new generation and aborts the previous
 * request; a result is applied only while its generation is still the current one, so a slow
 * lookup for an earlier query can never replace a newer answer, even when the provider ignores
 * the abort signal.
 */
export interface AsyncRunner {
  /**
   * Starts `task` (after `debounceMs`, if any). Anything started before is invalidated at once:
   * its result is dropped and its signal aborted. Returns this run's generation.
   */
  run: <T>(
    task: (signal: AbortSignal) => Promise<T>,
    apply: (value: T) => void,
    fail?: (error: unknown) => void,
  ) => number;
  /** Invalidates the pending and running work without starting any. */
  cancel: () => void;
  /** The current generation. */
  generation: () => number;
}

export interface AsyncRunnerOptions {
  /** Delay before the task starts; a newer `run` or `cancel` within it drops the task. */
  debounceMs?: number;
}

export function isAbortError(error: unknown): boolean {
  return error instanceof DOMException
    ? error.name === 'AbortError'
    : error instanceof Error && error.name === 'AbortError';
}

export function createAsyncRunner({ debounceMs = 0 }: AsyncRunnerOptions = {}): AsyncRunner {
  let generation = 0;
  let controller: AbortController | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const invalidate = () => {
    generation += 1;
    clearTimeout(timer);
    timer = undefined;
    controller?.abort();
    controller = null;
  };

  return {
    run<T>(
      task: (signal: AbortSignal) => Promise<T>,
      apply: (value: T) => void,
      fail?: (error: unknown) => void,
    ): number {
      invalidate();
      const mine = generation;
      const start = () => {
        timer = undefined;
        const own = new AbortController();
        controller = own;
        let pending: Promise<T>;
        try {
          pending = task(own.signal);
        } catch (error) {
          pending = Promise.reject(error instanceof Error ? error : new Error(String(error)));
        }
        pending.then(
          (value) => {
            if (mine === generation) apply(value);
          },
          (error: unknown) => {
            if (mine !== generation || isAbortError(error)) return;
            fail?.(error);
          },
        );
      };
      if (debounceMs > 0) timer = setTimeout(start, debounceMs);
      else start();
      return mine;
    },
    cancel: invalidate,
    generation: () => generation,
  };
}
