import { describe, expect, it } from 'vitest';
import {
  classLabel,
  cronText,
  errorClassText,
  formatDuration,
  formatTokens,
  fmtWhen,
  integrationName,
  lastRunDot,
  moduleName,
  nextText,
  outputKindLabel,
  pauseBanner,
  policySentence,
  readTags,
  reasonSentence,
  runStatusLabel,
  runsOn,
  successText,
  toolName,
  triggerSummaryText,
  triggersText,
  unavailableText,
  parseTriggerSummary,
} from './format';

const UTC = { viewerZone: 'UTC' };

describe('cronText (D9)', () => {
  it.each([
    ['0 * * * *', 'Every hour'],
    ['*/15 * * * *', 'Every 15 minutes'],
    ['*/1 * * * *', 'Every minute'],
    ['0 9 * * *', 'Every day at 09:00'],
    ['23 2 * * *', 'Every night at 02:23'],
    ['0 5 * * *', 'Every night at 05:00'],
    ['0 6 * * *', 'Every day at 06:00'],
    ['30 8 * * 1-5', 'Weekdays at 08:30'],
    ['0 8 * * 1', 'Mondays at 08:00'],
    ['0 8 * * 0', 'Sundays at 08:00'],
    ['0 8 * * 7', 'Sundays at 08:00'],
    ['0 8 * * 1,4', 'Mondays and Thursdays at 08:00'],
    ['0 8 * * 1,3,5', 'Mondays, Wednesdays and Fridays at 08:00'],
    ['0 10 1 * *', 'Monthly on day 1 at 10:00'],
    ['5 4 15 * *', 'Monthly on day 15 at 04:05'],
  ])('%s is "%s"', (cron, text) => {
    expect(cronText(cron, UTC)).toBe(text);
  });

  it('returns the raw cron for anything else', () => {
    expect(cronText('0 8 1-7 * 1', UTC)).toBe('0 8 1-7 * 1');
    expect(cronText('0 8,20 * * *', UTC)).toBe('0 8,20 * * *');
    expect(cronText('not a cron', UTC)).toBe('not a cron');
  });

  it('appends the zone when it differs from the viewer, after the time', () => {
    expect(cronText('23 2 * * *', { zone: 'UTC', viewerZone: 'Europe/Berlin' })).toBe(
      'Every night at 02:23 UTC',
    );
    expect(cronText('0 8 * * 1', { zone: 'Europe/Berlin', viewerZone: 'Europe/Berlin' })).toBe(
      'Mondays at 08:00',
    );
    expect(cronText('0 * * * *', { zone: 'UTC', viewerZone: 'Europe/Berlin' })).toBe('Every hour');
    expect(cronText('0 8 1-7 * 1', { zone: 'Asia/Tokyo', viewerZone: 'UTC' })).toBe(
      '0 8 1-7 * 1 (Asia/Tokyo)',
    );
  });

  it('treats Etc/UTC and UTC as the same zone', () => {
    expect(cronText('0 9 * * *', { zone: 'Etc/UTC', viewerZone: 'UTC' })).toBe(
      'Every day at 09:00',
    );
  });
});

describe('trigger summaries (D9)', () => {
  it('parses "<cron> (<zone>)" joined by "; "', () => {
    expect(parseTriggerSummary('0 9 * * 1 (Europe/Berlin); 0 * * * * (UTC)')).toEqual([
      { kind: 'cron', cron: '0 9 * * 1', zone: 'Europe/Berlin' },
      { kind: 'cron', cron: '0 * * * *', zone: 'UTC' },
    ]);
  });

  it('parses Manual', () => {
    expect(parseTriggerSummary('Manual')).toEqual([{ kind: 'manual' }]);
  });

  it('keeps an unparsable part as a raw cron in UTC', () => {
    expect(parseTriggerSummary('weird')).toEqual([{ kind: 'cron', cron: 'weird', zone: 'UTC' }]);
  });

  it('humanises the list text', () => {
    expect(triggerSummaryText('0 9 * * 1 (Europe/Berlin)', UTC)).toBe(
      'Mondays at 09:00 Europe/Berlin',
    );
    expect(triggerSummaryText('0 8 * * 1 (UTC); 0 * * * * (UTC)', UTC)).toBe(
      'Mondays at 08:00; Every hour',
    );
    expect(triggerSummaryText('Manual', UTC)).toBe('Manual');
  });

  it('humanises definition triggers; none or manual-only runs when started', () => {
    expect(triggersText([{ kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC' }], UTC)).toBe(
      'Mondays at 08:00',
    );
    expect(triggersText([{ kind: 'cron', cron: '0 8 * * 1' }], UTC)).toBe('Mondays at 08:00');
    expect(triggersText([{ kind: 'manual' }], UTC)).toBe('Runs when started');
    expect(triggersText([], UTC)).toBe('Runs when started');
    expect(triggersText(undefined, UTC)).toBe('Runs when started');
  });
});

describe('nextText', () => {
  const now = new Date('2026-10-20T10:00:00Z');
  it('shows the next fire, Paused or the manual wording', () => {
    expect(
      nextText({
        status: 'active',
        nextFire: '2026-10-27T11:00:00Z',
        scheduled: true,
        now,
        timeZone: 'UTC',
      }),
    ).toBe('Next: Oct 27 11:00');
    expect(
      nextText({ status: 'paused', nextFire: null, scheduled: true, now, timeZone: 'UTC' }),
    ).toBe('Next: Paused');
    expect(
      nextText({ status: 'active', nextFire: null, scheduled: false, now, timeZone: 'UTC' }),
    ).toBe('Runs when started');
    expect(
      nextText({ status: 'draft', nextFire: null, scheduled: true, now, timeZone: 'UTC' }),
    ).toBe('Starts when published');
  });
});

describe('fmtWhen (the mockup)', () => {
  const now = new Date('2026-10-20T10:00:00Z');
  it('says Today, Yesterday, Tomorrow, a weekday within a week, else the date', () => {
    expect(fmtWhen('2026-10-20T09:14:00Z', { now, timeZone: 'UTC' })).toBe('Today 09:14');
    expect(fmtWhen('2026-10-19T17:02:00Z', { now, timeZone: 'UTC' })).toBe('Yesterday 17:02');
    expect(fmtWhen('2026-10-21T02:23:00Z', { now, timeZone: 'UTC' })).toBe('Tomorrow 02:23');
    expect(fmtWhen('2026-10-24T08:00:00Z', { now, timeZone: 'UTC' })).toBe('Sat, Oct 24 08:00');
    expect(fmtWhen('2026-10-13T08:00:00Z', { now, timeZone: 'UTC' })).toBe('Oct 13 08:00');
  });

  it('uses the given time zone for the day and the clock', () => {
    expect(fmtWhen('2026-10-20T23:30:00Z', { now, timeZone: 'Europe/Berlin' })).toBe(
      'Tomorrow 01:30',
    );
  });
});

describe('durations, tokens, success', () => {
  it.each([
    [160_000, '2m 40s'],
    [48_000, '0m 48s'],
    [0, '0m 00s'],
    [5_000, '0m 05s'],
    [3_600_000, '1h 00m'],
    [4_980_000, '1h 23m'],
  ])('%d ms is %s', (ms, text) => {
    expect(formatDuration(ms)).toBe(text);
  });

  it('shows a dash for no duration', () => {
    expect(formatDuration(null)).toBe('–');
    expect(formatDuration(undefined)).toBe('–');
  });

  it.each([
    [0, '0'],
    [840, '840'],
    [1_500, '1.5k'],
    [9_999, '10k'],
    [84_300, '84k'],
    [999_999, '1M'],
    [1_234_567, '1.2M'],
    [12_000_000, '12M'],
  ])('%d tokens is %s', (n, text) => {
    expect(formatTokens(n)).toBe(text);
  });

  it('formats the success tile as succeeded/finished or a dash', () => {
    expect(successText({ succeeded: 13, finished: 14 })).toBe('93%');
    expect(successText({ succeeded: 0, finished: 0 })).toBe('–');
  });
});

describe('labels', () => {
  it('names the run statuses', () => {
    expect(
      (
        [
          'succeeded',
          'failed',
          'needs_review',
          'running',
          'queued',
          'skipped',
          'test',
          'cancelled',
          'timed_out',
        ] as const
      ).map(runStatusLabel),
    ).toEqual([
      'Done',
      'Failed',
      'Needs review',
      'Running',
      'Queued',
      'Skipped',
      'Test',
      'Cancelled',
      'Timed out',
    ]);
  });

  it('draws the last-run dot', () => {
    expect(lastRunDot(null)).toBe('none');
    expect(lastRunDot(undefined)).toBe('none');
    expect(lastRunDot('failed')).toBe('bad');
    expect(lastRunDot('timed_out')).toBe('bad');
    expect(lastRunDot('succeeded')).toBe('good');
    expect(lastRunDot('needs_review')).toBe('good');
  });

  it('names classes and where they run', () => {
    expect(classLabel('workflow')).toBe('Workflow');
    expect(classLabel('agent')).toBe('Agent');
    expect(classLabel('sandbox')).toBe('VM');
    expect(runsOn('workflow')).toBe('Coded workflow (no VM)');
    expect(runsOn('agent')).toBe('Agent without a machine');
    expect(runsOn('sandbox')).toBe(
      'A fresh wrapt VM per run; the account is borrowed from the shared pool',
    );
  });

  it('names modules, tools, output kinds and reads', () => {
    expect(moduleName('tasks')).toBe('Tasks');
    expect(moduleName('ab')).toBe('A/B tests');
    expect(moduleName('web')).toBe('Web analytics');
    expect(moduleName('mystery')).toBe('Mystery');
    expect(toolName('notes.create')).toBe('Create notes');
    expect(toolName('tasks.create')).toBe('Create tasks');
    expect(toolName('crm.update_company')).toBe('Update company in CRM');
    expect(outputKindLabel('entity_patch')).toBe('Field change');
    expect(outputKindLabel('entity_create')).toBe('New item');
    expect(
      readTags({
        integrations: ['github'],
        internet: { search: true, fetch: true },
      }),
    ).toEqual(['GitHub', 'Web search', 'Read web pages']);
    expect(readTags({})).toEqual([]);
  });
});

describe('policy sentences (D9)', () => {
  it('words the three policies', () => {
    expect(policySentence({ policy: 'direct' })).toBe('Apply automatically');
    expect(policySentence({ policy: 'review' })).toBe('Every result needs approval');
    expect(policySentence({ policy: 'direct_above', min_confidence: 0.8 })).toBe(
      'Apply at 80% confidence or higher, review the rest',
    );
    expect(policySentence({ policy: 'direct_above', min_confidence: 0.725 })).toBe(
      'Apply at 73% confidence or higher, review the rest',
    );
  });
});

describe('error classes in words (D9)', () => {
  it('words each class', () => {
    expect(errorClassText('limit_exceeded')).toBe('The run hit its tool-call limit');
    expect(errorClassText('timeout', { wallClockMinutes: 10 })).toBe('Timed out after 10 minutes');
    expect(errorClassText('timeout')).toBe('The run timed out');
    expect(errorClassText('permission_revoked')).toBe(
      'The owner lost access to what the loop uses',
    );
    expect(errorClassText('invalid_definition')).toBe('The loop’s settings are not valid');
    expect(errorClassText('refusal')).toBe('The model declined to do the task');
    expect(errorClassText('precondition_error')).toBe('A check before the run failed');
    expect(errorClassText('executor_error')).toBe('The run stopped on an error');
    expect(errorClassText(null)).toBe('The run stopped on an error');
  });
});

describe('pause banners (D7)', () => {
  const opts = { timeZone: 'UTC', now: new Date('2026-10-20T10:00:00Z') };
  it('words a manual pause with the date and the person', () => {
    expect(
      pauseBanner(
        {
          cause: 'manual',
          reason: 'Fired on renewals',
          paused_at: '2026-10-13T09:00:00Z',
          cancel_running: false,
        },
        { by: 'Maya Lin', ...opts },
      ),
    ).toBe('Paused Oct 13 by Maya Lin: Fired on renewals');
    expect(
      pauseBanner(
        {
          cause: 'manual',
          reason: 'Fired on renewals',
          paused_at: '2026-10-13T09:00:00Z',
          cancel_running: false,
        },
        opts,
      ),
    ).toBe('Paused Oct 13: Fired on renewals');
  });

  it('words the automatic causes', () => {
    expect(
      pauseBanner(
        { cause: 'auto_failures', reason: 'Paused after 3 failed runs', cancel_running: false },
        opts,
      ),
    ).toBe('Paused after 3 failed runs in a row');
    expect(
      pauseBanner(
        { cause: 'permission_revoked', reason: 'The owner lost access.', cancel_running: false },
        opts,
      ),
    ).toBe('Stopped: The owner lost access.');
    expect(
      pauseBanner({ cause: 'frozen', reason: 'Audit week', cancel_running: false }, opts),
    ).toBe('Frozen by an admin: Audit week');
    expect(
      pauseBanner({ cause: 'frozen', reason: 'Frozen by an admin', cancel_running: false }, opts),
    ).toBe('Frozen by an admin');
    expect(pauseBanner({ cause: 'moving', cancel_running: false }, opts)).toBe(
      'Paused while Wrapt is moving',
    );
  });
});

describe('unavailable reasons (D7, D11)', () => {
  it('words the missing items and never names a phase', () => {
    expect(
      unavailableText({
        missing: ['integration acme', 'sandbox host'],
        available_in: 'Phase 2, with the Acme connection and sandbox threads',
      }),
    ).toBe('Not available yet: it needs the Acme integration and a sandbox host.');
    expect(unavailableText({ missing: ['AI service'], available_in: null })).toBe(
      'Not available yet: it needs the AI service.',
    );
    expect(unavailableText({ missing: [], available_in: null })).toBe('Not available yet.');
  });
});

describe('problem reasons in sentences (D4)', () => {
  it.each([
    ['class_unavailable', 'This kind of loop cannot run in this workspace yet.'],
    ['loop_not_active', 'The loop is not active, so this is not possible now.'],
    ['not_owner', 'Only the loop’s owner or an admin can do this.'],
    ['access_changed', 'What the loop can read or write changed. Review the access again.'],
    ['draft_is_for_tests', 'A draft can only be tested, not run for real. Publish it first.'],
    ['admin_only', 'Only an admin can choose this.'],
    ['limit_exceeded', 'A limit was exceeded.'],
    ['invalid_definition', 'Some settings of the loop are not valid.'],
  ])('%s', (reason, sentence) => {
    expect(reasonSentence(reason)).toBe(sentence);
  });

  it('prefers the server detail for class_unavailable when given, and has a fallback', () => {
    expect(reasonSentence('class_unavailable', 'the sandbox class needs a sandbox host')).toBe(
      'This kind of loop cannot run in this workspace yet: the sandbox class needs a sandbox host.',
    );
    expect(reasonSentence(undefined)).toBeUndefined();
    expect(reasonSentence('something_new')).toBeUndefined();
  });
});

describe('integrationName', () => {
  it('keeps the core provider name and capitalises any other id', () => {
    expect(integrationName('github')).toBe('GitHub');
    expect(integrationName('acme')).toBe('Acme');
    expect(integrationName('acme')).toBe('Acme');
  });
});
