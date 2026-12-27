import { CircleCheck, CircleX } from 'lucide-react';

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
interface Policy {
  mode: string;
  guards: { name: string; passed: boolean }[];
  outcome: string;
  min_confidence?: number;
  fallback?: { code: string };
}
function isPolicy(value: unknown): value is Policy {
  return (
    object(value) &&
    typeof value.mode === 'string' &&
    typeof value.outcome === 'string' &&
    Array.isArray(value.guards) &&
    value.guards.every(
      (guard: unknown) =>
        object(guard) && typeof guard.name === 'string' && typeof guard.passed === 'boolean',
    ) &&
    (value.min_confidence == null ||
      (typeof value.min_confidence === 'number' && Number.isFinite(value.min_confidence))) &&
    (value.fallback == null || (object(value.fallback) && typeof value.fallback.code === 'string'))
  );
}

export function GuardResults({ value }: { value: unknown }) {
  if (!isPolicy(value)) return null;
  return (
    <section
      aria-label="Guard results"
      className="space-y-2 rounded-md border border-line bg-sunken p-3 text-sm"
    >
      <h3 className="font-medium">Guard results</h3>
      <p>Mode: {value.mode}</p>
      <ul className="space-y-1">
        {value.guards.map((guard, index) => (
          <li key={index} className="flex items-center gap-2">
            {guard.passed ? (
              <CircleCheck aria-hidden="true" className="size-4 text-good-ink" />
            ) : (
              <CircleX aria-hidden="true" className="size-4 text-bad-ink" />
            )}
            <span>
              {guard.name}: {guard.passed ? 'Passed' : 'Failed'}
            </span>
          </li>
        ))}
      </ul>
      <p>Outcome: {value.outcome}</p>
      {typeof value.min_confidence === 'number' && (
        <p>Minimum confidence: {Math.round(value.min_confidence * 100)}%</p>
      )}
      {value.fallback && <p>Fallback: {value.fallback.code}</p>}
    </section>
  );
}
