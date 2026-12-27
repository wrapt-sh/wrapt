import { describe, expect, it } from 'vitest';
import { agentOf } from './attribution';

describe('agentOf (threads-composer D4)', () => {
  it('gives a vendor logo only to that vendor, the loop drawing to a loop run', () => {
    expect(agentOf({ agent: { provider: 'claude_code', kind: 'thread' } }, 'TH-2')).toEqual({
      agent: 'claude',
      label: 'Claude Code',
    });
    expect(agentOf({ agent: { provider: 'codex', kind: 'thread' } }, 'TH-2')).toEqual({
      agent: 'codex',
      label: 'Codex',
    });
    expect(agentOf(null, 'L-3/run-1')).toEqual({ agent: 'loop', label: 'Loop' });
  });

  it('draws an agent it cannot place with the fallback mark, not the Loops drawing', () => {
    // Agent tokens carry the provider "unknown" today.
    expect(agentOf({ agent: { provider: 'unknown', kind: 'thread' } }, 'TH-5')).toEqual({
      agent: 'agent',
      label: 'Agent',
    });
  });
});
