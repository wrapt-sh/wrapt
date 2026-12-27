import { compactTokens, formatDuration } from '../format';
import type { Thread } from '../types';
import { Section } from './Section';

/**
 * Usage (D9, D12): tokens by type per model and machine time. Never dollars (the owner decided that
 * no cost shows anywhere) and no account windows: the account is not the thread's business.
 */
export function UsageSection({ thread }: { thread: Thread }) {
  const { models, machine_seconds: seconds } = thread.usage;
  return (
    <Section title="Usage">
      <div className="flex flex-col gap-2.5">
        {models.map((m) => (
          <div key={m.model} className="flex flex-col gap-0.5 text-sm">
            <span className="font-mono text-2xs text-fg-2">{m.model}</span>
            <span className="text-fg-3">
              Input {compactTokens(m.input)} · Output {compactTokens(m.output)}
            </span>
            <span className="text-fg-3">
              Cache read {compactTokens(m.cache_read)} · Cache write {compactTokens(m.cache_write)}
            </span>
          </div>
        ))}
        <div className="flex items-center justify-between text-sm">
          <span className="text-fg-3">Machine time</span>
          <span>{formatDuration(seconds)}</span>
        </div>
      </div>
    </Section>
  );
}
