import { describe, expect, it } from 'vitest';
import {
  agentName,
  bucketStatusLabel,
  capacityLine,
  clockTime,
  compactTokens,
  filterLabel,
  statusPill,
  threadGlyph,
  formatDuration,
  percentText,
  pillLabel,
  pillTone,
  queueLine,
  queueReasonPoolLink,
  hasNoWorkingAccount,
  isRunnerQueueReason,
  queueReasonText,
  sizeLabel,
  stepDuration,
  windowText,
} from './format';
import type { ThreadAgent } from './types';

describe('pillLabel (PRD-04 section 6)', () => {
  it.each([
    [{ pill: 'running' }, 'Working'],
    [{ pill: 'starting' }, 'Starting'],
    [{ pill: 'waiting_for_you', waiting_reason: 'reply' }, 'Waiting for you'],
    [{ pill: 'waiting_for_you', waiting_reason: 'approval' }, 'Waiting for you'],
    [{ pill: 'waiting_for_you', waiting_reason: null }, 'Waiting for you'],
    [{ pill: 'idle' }, 'Idle'],
    [{ pill: 'idle', waiting_reason: 'reply' }, 'Idle'],
    // THR-FR-100: a thread that waits for capacity keeps its status's pill.
    [{ pill: 'idle', waiting_reason: 'capacity' }, 'Idle'],
    [{ pill: 'suspended' }, 'Suspended'],
    [{ pill: 'queued' }, 'Queued'],
    [{ pill: 'done' }, 'Done'],
    [{ pill: 'failed' }, 'Failed'],
  ] as const)('%j reads %s', (thread, label) => {
    expect(pillLabel(thread)).toBe(label);
  });

  it('gives each pill a tone for the mockup colours', () => {
    expect(pillTone({ pill: 'running' })).toBe('run');
    expect(pillTone({ pill: 'starting' })).toBe('run');
    expect(pillTone({ pill: 'waiting_for_you' })).toBe('idle');
    expect(pillTone({ pill: 'idle' })).toBe('done');
    expect(pillTone({ pill: 'queued' })).toBe('idle');
    expect(pillTone({ pill: 'suspended' })).toBe('done');
    expect(pillTone({ pill: 'done' })).toBe('done');
    expect(pillTone({ pill: 'failed' })).toBe('bad');
  });
});

describe('agentName and sizeLabel', () => {
  it('names the agents as the mockup does', () => {
    expect(agentName('claude')).toBe('Claude Code');
    expect(agentName('codex')).toBe('Codex');
    expect(agentName('opencode')).toBe('OpenCode');
  });

  it('names an agent this build does not know by its id, so its fallback mark has a letter (TC1)', () => {
    // A tab opened before a deploy that adds an agent gets ids its client does not list.
    expect(agentName('goose' as ThreadAgent)).toBe('goose');
  });

  it('writes a size as vCPU and GB with a middle dot', () => {
    expect(sizeLabel('2x8')).toBe('2 vCPU · 8 GB');
    expect(sizeLabel('4x16')).toBe('4 vCPU · 16 GB');
    expect(sizeLabel('8x32')).toBe('8 vCPU · 32 GB');
    expect(sizeLabel('16x64')).toBe('16 vCPU · 64 GB');
  });

  it('prefers the server label, normalising its hyphen to a middle dot', () => {
    const options = [{ size: '4x16', label: '4 vCPU - 16 GB' }] as const;
    expect(sizeLabel('4x16', options)).toBe('4 vCPU · 16 GB');
    expect(sizeLabel('2x8', options)).toBe('2 vCPU · 8 GB');
  });
});

describe('formatDuration', () => {
  it.each([
    [0, '0 s'],
    [14, '14 s'],
    [59, '59 s'],
    [60, '1 min'],
    [65, '1 min 5 s'],
    [125, '2 min 5 s'],
    [3600, '1 h'],
    [3725, '1 h 2 min'],
    [7260, '2 h 1 min'],
  ])('%i s reads %s', (seconds, text) => {
    expect(formatDuration(seconds)).toBe(text);
  });

  it('rounds fractions and floors negatives at zero', () => {
    expect(formatDuration(14.4)).toBe('14 s');
    expect(formatDuration(-3)).toBe('0 s');
  });

  it('measures a step from its timestamps, or says nothing without them', () => {
    expect(
      stepDuration({ started_at: '2026-10-25T10:00:00Z', finished_at: '2026-10-25T10:01:05Z' }),
    ).toBe('1 min 5 s');
    expect(
      stepDuration(
        { started_at: '2026-10-25T10:00:00Z', finished_at: null },
        Date.parse('2026-10-25T10:00:14Z'),
      ),
    ).toBe('14 s');
    expect(stepDuration({ started_at: null, finished_at: null })).toBeNull();
  });
});

describe('window and percent text', () => {
  it('says Not reported where the window is not reported', () => {
    expect(windowText(null)).toBe('Not reported');
    expect(windowText(undefined)).toBe('Not reported');
  });

  it('rounds to a whole percent and clamps to 0 to 100', () => {
    expect(windowText(62.4)).toBe('62%');
    expect(windowText(0)).toBe('0%');
    expect(windowText(140)).toBe('100%');
    expect(percentText(-5)).toBe('0%');
  });
});

describe('queueLine, clockTime and compactTokens', () => {
  it('formats a local clock time as HH:MM', () => {
    expect(clockTime(new Date(2026, 9, 25, 14, 5).toISOString())).toBe('14:05');
    expect(clockTime(new Date(2026, 9, 25, 7, 30).toISOString())).toBe('07:30');
  });

  it('writes the queue line from position and estimate', () => {
    const at = new Date(2026, 9, 25, 14, 5).toISOString();
    expect(queueLine(2, at)).toBe('Queued: position 2 · about 14:05');
    expect(queueLine(1, null)).toBe('Queued: position 1');
    expect(queueLine(null, null)).toBe('Queued');
  });

  it('abbreviates token counts', () => {
    expect(compactTokens(950)).toBe('950');
    expect(compactTokens(12_400)).toBe('12.4k');
    expect(compactTokens(1_250_000)).toBe('1.3M');
  });
});

describe('bucketStatusLabel', () => {
  const at = new Date(2026, 9, 25, 16, 0).toISOString();
  it.each([
    [{ status: 'ok', in_use: 1, slots: 1 }, 'In use'],
    [{ status: 'ok', in_use: 0, slots: 1 }, 'Free'],
    [{ status: 'cooling', in_use: 0, slots: 1, cooling_until: at }, 'Resets 16:00'],
    [{ status: 'cooling', in_use: 0, slots: 1, cooling_until: null }, 'Cooling down'],
    [{ status: 'unhealthy', in_use: 0, slots: 1 }, 'Unhealthy'],
    [{ status: 'disabled', in_use: 0, slots: 1 }, 'Disabled'],
    [{ status: 'draining', in_use: 1, slots: 1 }, 'Draining'],
  ] as const)('%j reads %s', (bucket, label) => {
    expect(bucketStatusLabel(bucket)).toBe(label);
  });
});

describe('queueReasonText (D16.2)', () => {
  it.each([
    [
      'pooled_acceptance_required',
      'claude',
      'Only shared Claude Code accounts are set up, and no admin has accepted shared logins yet.',
    ],
    [
      'pooled_acceptance_required',
      'codex',
      'Only shared Codex accounts are set up, and no admin has accepted shared logins yet.',
    ],
    [
      'no_free_seat',
      'claude',
      'No Claude Code account is free right now; the thread starts when one frees up.',
    ],
    [
      'no_free_seat',
      'codex',
      'No Codex account is free right now; the thread starts when one frees up.',
    ],
    ['capacity', 'claude', 'All machines are busy; the thread starts when one frees up.'],
    ['capacity', 'codex', 'All machines are busy; the thread starts when one frees up.'],
  ] as const)('%s for %s', (reason, agent, sentence) => {
    expect(queueReasonText(reason, agent)).toBe(sentence);
  });

  it('says no account works, instead of waiting for one to free up, when none has a working credential', () => {
    expect(queueReasonText('no_free_seat', 'claude', null, true)).toBe(
      'No Claude Code account has a working credential, so the thread cannot start.',
    );
    // Accounts that are only busy keep today's sentence.
    expect(queueReasonText('no_free_seat', 'claude', null, false)).toBe(
      'No Claude Code account is free right now; the thread starts when one frees up.',
    );
  });

  describe("hasNoWorkingAccount (the agent's own provider, healthy accounts only)", () => {
    const cred = { fingerprint: 'sk-ant-oat01-…ab12' } as never;
    const seat = (
      provider: 'anthropic' | 'openai' | 'anthropic_api' | 'openai_api',
      status: string,
      credential: unknown = cred,
    ) => ({ provider, status, credential }) as never;

    it('is true for one unhealthy Claude seat', () => {
      expect(hasNoWorkingAccount([seat('anthropic', 'unhealthy')], 'claude')).toBe(true);
    });

    it('is true for a healthy Codex seat when asked about Claude, and the other way round', () => {
      expect(hasNoWorkingAccount([seat('openai', 'ok')], 'claude')).toBe(true);
      expect(hasNoWorkingAccount([seat('anthropic', 'ok')], 'codex')).toBe(true);
    });

    it('is false while a seat of that provider works, busy or cooling included', () => {
      expect(hasNoWorkingAccount([seat('anthropic', 'ok')], 'claude')).toBe(false);
      expect(hasNoWorkingAccount([seat('anthropic', 'cooling')], 'claude')).toBe(false);
      expect(
        hasNoWorkingAccount([seat('anthropic', 'unhealthy'), seat('anthropic', 'ok')], 'claude'),
      ).toBe(false);
    });

    it("counts only OpenCode's API-key accounts for OpenCode, either vendor (OS5c-1)", () => {
      expect(hasNoWorkingAccount([seat('anthropic', 'ok'), seat('openai', 'ok')], 'opencode')).toBe(
        true,
      );
      expect(hasNoWorkingAccount([seat('openai_api', 'ok')], 'opencode')).toBe(false);
      expect(hasNoWorkingAccount([seat('anthropic_api', 'cooling')], 'opencode')).toBe(false);
      expect(hasNoWorkingAccount([seat('anthropic_api', 'ok')], 'claude')).toBe(true);
      expect(hasNoWorkingAccount([seat('openai_api', 'ok')], 'codex')).toBe(true);
    });

    it('is true for disabled, draining and credential-less seats, and for no seats', () => {
      for (const status of ['disabled', 'draining'])
        expect(hasNoWorkingAccount([seat('anthropic', status)], 'claude')).toBe(true);
      expect(hasNoWorkingAccount([seat('anthropic', 'ok', null)], 'claude')).toBe(true);
      expect(hasNoWorkingAccount([], 'claude')).toBe(true);
    });
  });

  describe('the runner reasons (OV4a)', () => {
    const lastSeen = new Date(2026, 11, 1, 14, 5).toISOString();

    it('says the runner is full, with the counts when it announced a cap', () => {
      expect(
        queueReasonText('runner_busy', 'claude', { name: 'Mac Mini', running: 4, max_running: 4 }),
      ).toBe('Mac Mini is full (4/4); the thread will start when a slot frees.');
      expect(
        queueReasonText('runner_busy', 'claude', {
          name: 'Mac Mini',
          running: 4,
          max_running: null,
        }),
      ).toBe('Mac Mini is full; the thread will start when a slot frees.');
    });

    it('says the runner is offline, and since when', () => {
      expect(
        queueReasonText('runner_offline', 'codex', {
          name: 'Mac Mini',
          running: 0,
          max_running: null,
          last_seen: lastSeen,
        }),
      ).toBe('Mac Mini is offline (last seen 14:05); the thread will start when it reconnects.');
      expect(
        queueReasonText('runner_offline', 'codex', {
          name: 'Mac Mini',
          running: 0,
          last_seen: null,
        }),
      ).toBe('Mac Mini has not connected yet; the thread will start when it connects.');
    });

    it('says that the runner starts, and about how long', () => {
      expect(
        queueReasonText('runner_offline', 'claude', {
          name: 'lab-docker',
          running: 0,
          last_seen: lastSeen,
          state: 'offline',
          starting_until: new Date(Date.now() + 90_000).toISOString(),
        }),
      ).toBe('lab-docker is starting (about 2 min); the thread will start when it is ready.');
    });

    it('tells a person who may not use the runner to ask an administrator', () => {
      expect(
        queueReasonText('runner_not_allowed', 'claude', { name: 'Mac Mini', running: 0 }),
      ).toBe('You may not use Mac Mini; ask an administrator.');
    });

    it('speaks of "The runner" when the server named none', () => {
      expect(queueReasonText('runner_busy', 'claude')).toBe(
        'The runner is full; the thread will start when a slot frees.',
      );
    });
  });

  describe('runner_unavailable (OV4e): the runner takes no new threads', () => {
    it.each([
      ['draining', 'lab-docker is draining and takes no new threads.'],
      ['disabled', 'lab-docker is turned off.'],
      ['retired', 'lab-docker was unpaired.'],
    ] as const)('says %s', (state, sentence) => {
      expect(
        queueReasonText('runner_unavailable', 'claude', { name: 'lab-docker', running: 0, state }),
      ).toBe(sentence);
    });

    it('still says something when the server sent no state', () => {
      expect(
        queueReasonText('runner_unavailable', 'claude', { name: 'lab-docker', running: 0 }),
      ).toBe('lab-docker takes no new threads.');
      expect(queueReasonText('runner_unavailable', 'claude')).toBe(
        'The runner takes no new threads.',
      );
    });

    it('says a pinned thread on an unpaired runner waits as offline with the state retired', () => {
      const lastSeen = new Date(2026, 11, 1, 14, 5).toISOString();
      expect(
        queueReasonText('runner_offline', 'claude', {
          name: 'lab-docker',
          running: 0,
          last_seen: lastSeen,
          state: 'retired',
        }),
      ).toBe('lab-docker was unpaired.');
    });

    it('keeps the OV4a sentences when the state is the usual one', () => {
      expect(
        queueReasonText('runner_busy', 'claude', {
          name: 'mac-mini',
          running: 2,
          max_running: 2,
          state: 'full',
        }),
      ).toBe('mac-mini is full (2/2); the thread will start when a slot frees.');
    });
  });
});

describe('local_model_elsewhere (OS5d-1): a local model on a runner that is not this computer', () => {
  it('names the runner and says where a local model runs', () => {
    expect(
      queueReasonText('local_model_elsewhere', 'opencode', { name: 'lab-docker', running: 0 }),
    ).toBe(
      'lab-docker runs somewhere else. A local model runs only for agents in folders on this computer.',
    );
    expect(queueReasonPoolLink('local_model_elsewhere')).toBeNull();
    expect(isRunnerQueueReason('local_model_elsewhere')).toBe(true);
  });
});

describe('queueReasonPoolLink', () => {
  it('asks for acceptance on the first reason and opens the pool otherwise', () => {
    expect(queueReasonPoolLink('pooled_acceptance_required')).toBe('/admin/threads.pool?accept=1');
    expect(queueReasonPoolLink('no_free_seat')).toBe('/admin/threads.pool');
    expect(queueReasonPoolLink('capacity')).toBe('/admin/threads.pool');
    expect(queueReasonPoolLink('runner_busy')).toBeNull();
    expect(queueReasonPoolLink('runner_offline')).toBeNull();
    expect(queueReasonPoolLink('runner_not_allowed')).toBeNull();
    expect(queueReasonPoolLink('runner_unavailable')).toBeNull();
  });
});

describe('capacityLine', () => {
  const at = new Date(2026, 9, 25, 14, 5).toISOString();
  it('says when a thread waiting for capacity resumes', () => {
    expect(
      capacityLine({
        pill: 'idle',
        waiting_reason: 'capacity',
        capacity_resumes_at: at,
      }),
    ).toBe('Waiting for capacity; resumes at 14:05');
  });

  it('says only that it waits when the server gives no time', () => {
    expect(
      capacityLine({
        pill: 'idle',
        waiting_reason: 'capacity',
        capacity_resumes_at: null,
      }),
    ).toBe('Waiting for capacity');
  });

  it('also speaks for a running thread whose next turn waits for capacity', () => {
    expect(
      capacityLine({ pill: 'running', waiting_reason: 'capacity', capacity_resumes_at: at }),
    ).toBe('Waiting for capacity; resumes at 14:05');
  });

  it('has no line for any other wait', () => {
    expect(
      capacityLine({ pill: 'idle', waiting_reason: 'reply', capacity_resumes_at: at }),
    ).toBeNull();
    expect(
      capacityLine({ pill: 'waiting_for_you', waiting_reason: 'reply', capacity_resumes_at: at }),
    ).toBeNull();
    expect(
      capacityLine({ pill: 'running', waiting_reason: null, capacity_resumes_at: at }),
    ).toBeNull();
  });
});

describe('statusPill', () => {
  it('maps a bare status; idle is Idle', () => {
    expect(statusPill('idle')).toBe('idle');
    expect(statusPill('running')).toBe('running');
    expect(statusPill('provisioning')).toBe('starting');
    expect(statusPill('resuming')).toBe('starting');
    expect(statusPill('nope')).toBeNull();
  });
});

describe('threadGlyph (threads-composer D3, the TC2 table)', () => {
  const at = new Date(2026, 9, 25, 14, 5).toISOString();
  it.each([
    [
      'running with a pending approval',
      { status: 'running', pending_approvals: 1 },
      'waiting',
      'Waiting for you',
    ],
    [
      'queued with a pending approval',
      { status: 'queued', pending_approvals: 2 },
      'waiting',
      'Waiting for you',
    ],
    [
      'idle, approval timed out',
      { status: 'idle', waiting_reason: 'approval' },
      'waiting',
      'Waiting for you',
    ],
    [
      'running, waiting for capacity',
      { status: 'running', waiting_reason: 'capacity', capacity_resumes_at: at },
      'idle',
      'Waiting for capacity; resumes at 14:05',
    ],
    ['running', { status: 'running' }, 'working', 'Working'],
    ['provisioning', { status: 'provisioning' }, 'working', 'Starting'],
    ['resuming', { status: 'resuming' }, 'working', 'Starting'],
    ['queued', { status: 'queued' }, 'idle', 'Queued'],
    ['idle, reply', { status: 'idle', waiting_reason: 'reply' }, 'idle', 'Idle'],
    ['idle', { status: 'idle' }, 'idle', 'Idle'],
    [
      'idle, capacity',
      { status: 'idle', waiting_reason: 'capacity', capacity_resumes_at: at },
      'idle',
      'Waiting for capacity; resumes at 14:05',
    ],
    [
      'idle, capacity, no time',
      { status: 'idle', waiting_reason: 'capacity' },
      'idle',
      'Waiting for capacity',
    ],
    ['suspended', { status: 'suspended' }, 'idle', 'Suspended'],
    ['done', { status: 'done', result: 'PR opened' }, null, 'Done: PR opened'],
    ['done without a result', { status: 'done' }, null, 'Done'],
    [
      'failed',
      { status: 'failed', failure: { class: 'timeout', detail: 'Timed out after 2 h' } },
      'failed',
      'Failed: Timed out after 2 h',
    ],
    [
      'failed, class only',
      { status: 'failed', failure: { class: 'repo_access' } },
      'failed',
      'Failed: no access to a repository',
    ],
    ['failed without a reason', { status: 'failed' }, 'failed', 'Failed'],
  ] as const)('%s', (_name, thread, glyph, tip) => {
    expect(threadGlyph(thread)).toEqual({ glyph, tip });
  });

  it('keeps a pending approval from reviving a finished thread', () => {
    expect(threadGlyph({ status: 'done', pending_approvals: 1 }).glyph).toBeNull();
    expect(threadGlyph({ status: 'failed', pending_approvals: 1 }).glyph).toBe('failed');
  });

  it('names the runner of a queued thread when it is known', () => {
    expect(threadGlyph({ status: 'queued' }, 'lab-docker').tip).toBe(
      'Queued: waits for lab-docker',
    );
  });
});

describe('filterLabel (mockup thSide)', () => {
  const all = [
    { agent: 'claude', label: 'Claude Code' },
    { agent: 'codex', label: 'Codex' },
  ];
  it('is empty with no filter', () => {
    expect(filterLabel(false, undefined, all)).toBe('');
  });
  it('says Mine, then the agents shown', () => {
    expect(filterLabel(true, undefined, all)).toBe('Mine');
    expect(filterLabel(false, ['claude'], all)).toBe('Claude Code');
    expect(filterLabel(true, ['codex'], all)).toBe('Mine · Codex');
  });
  it('names the hidden agents when they are the fewer', () => {
    const three = [...all, { agent: 'gemini', label: 'Gemini' }];
    expect(filterLabel(false, ['claude', 'codex'], three)).toBe('Hiding Gemini');
    expect(filterLabel(false, ['claude', 'codex', 'gemini'], three)).toBe('');
    expect(filterLabel(false, ['claude'], three)).toBe('Claude Code');
  });
});
