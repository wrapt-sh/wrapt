import { describe, expect, it } from 'vitest';
import { planUnavailable } from './model-controls';
import { options } from './new-thread/model-options.fixture';

const CODEX = options.agents.find((a) => a.agent === 'codex')?.models[0] ?? '';

describe('planUnavailable (TC5)', () => {
  it('offers Plan first for a Claude model and names the agent for Codex', () => {
    expect(planUnavailable(options, 'claude', 'opus-5-5')).toBeUndefined();
    expect(planUnavailable(options, 'codex', CODEX)).toBe('Not available for Codex');
  });

  it('does not disable Plan first while the options are unknown', () => {
    // The server still refuses a model without plan mode (`422 /plan`).
    expect(planUnavailable(undefined, 'claude', 'opus-5-5')).toBeUndefined();
  });
});
