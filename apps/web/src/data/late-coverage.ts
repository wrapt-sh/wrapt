import { defaultTopicsFor } from '@wrapt/api-client/realtime';
import type { Coverage } from './coverage';
import { noCoverage } from './coverage';

/** What the realtime client contributes to coverage (`RealtimeClient` satisfies it). */
export interface CoverageSource {
  whenCovered: (topics: string[], options: { timeoutMs?: number }) => Promise<boolean>;
  isCovered: (topic: string) => boolean;
}

/**
 * A `Coverage` whose realtime source is attached later. The data layer is created by the
 * persistence boot step, before the realtime client exists (the client connects only after the
 * cache is restored, plan D12b), so the layer gets this adapter and the realtime step `bind`s the
 * client to it. Unbound it behaves as `noCoverage`: nothing is covered, so nothing is persistable.
 * `topicsFor` is the bridge's default key to topic mapping in both cases.
 */
export interface LateCoverage extends Coverage {
  bind: (source: CoverageSource | undefined) => void;
}

export function createLateCoverage(): LateCoverage {
  let source: CoverageSource | undefined;
  return {
    bind: (next) => {
      source = next;
    },
    whenCovered: (topics, options) =>
      source ? source.whenCovered([...topics], options) : noCoverage.whenCovered(topics, options),
    isCovered: (topic) => source?.isCovered(topic) ?? false,
    topicsFor: (queryKey) => defaultTopicsFor(queryKey),
  };
}

export function isLateCoverage(coverage: Coverage): coverage is LateCoverage {
  return typeof (coverage as Partial<LateCoverage>).bind === 'function';
}
