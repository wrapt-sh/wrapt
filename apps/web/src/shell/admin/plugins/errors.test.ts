import { ApiError, type ProblemDocument } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { changedList, pluginErrorMessage } from './errors';
import type { PluginAction, PluginRow } from './model';

const tasks: PluginRow = {
  id: 'tasks',
  name: 'Tasks',
  version: '0.1.0',
  tier: 'native',
  kind: 'module',
  state: 'enabled',
  removable: false,
  core: false,
  requires: [],
  marketplace: 'first-party',
  updated_at: '2026-11-20T10:00:00Z',
};
const names = new Map([
  ['tasks', 'Tasks'],
  ['crm', 'CRM'],
  ['notes', 'Notes'],
  ['boards', 'Boards'],
]);

function conflict(moduleCode: string, extra: Record<string, unknown> = {}): ApiError {
  const problem = {
    type: 'about:blank',
    title: 'Conflict',
    status: 409,
    code: 'conflict',
    module_code: moduleCode,
    ...extra,
  } as ProblemDocument;
  return new ApiError({ kind: 'conflict', status: 409, problem });
}

function status(
  kind: ApiError['kind'],
  code: string,
  httpStatus: number,
  moduleCode?: string,
): ApiError {
  const problem = {
    type: 'about:blank',
    title: code,
    status: httpStatus,
    code,
    ...(moduleCode === undefined ? {} : { module_code: moduleCode }),
  } as ProblemDocument;
  return new ApiError({ kind, status: httpStatus, problem });
}

const run = (e: unknown, action: PluginAction = 'disable') =>
  pluginErrorMessage(e, action, tasks, names);

describe('pluginErrorMessage: refusals keyed by module_code', () => {
  it('plugin_required_by names the dependents', () => {
    const r = run(conflict('plugin_required_by', { required_by: ['crm', 'boards'] }));
    expect(r.title).toBe("Couldn't switch off Tasks");
    expect(r.detail).toBe(
      "Can't switch off Tasks: CRM and Boards require it. Switch those off first.",
    );
    expect(r.blockers).toEqual([]);
  });

  it('plugin_required_by lists three dependents with commas and falls back to the id', () => {
    const r = run(conflict('plugin_required_by', { required_by: ['crm', 'boards', 'mystery'] }));
    expect(r.detail).toBe(
      "Can't switch off Tasks: CRM, Boards and mystery require it. Switch those off first.",
    );
  });

  it('plugin_required_by without the extension stays readable, and says remove for Remove', () => {
    expect(run(conflict('plugin_required_by')).detail).toBe(
      "Can't switch off Tasks: other plugins require it. Switch those off first.",
    );
    expect(run(conflict('plugin_required_by', { required_by: ['crm'] }), 'remove').detail).toBe(
      "Can't remove Tasks: CRM requires it. Switch those off first.",
    );
  });

  it('plugin_requires_disabled names what must be enabled first', () => {
    expect(
      run(conflict('plugin_requires_disabled', { requires: ['notes'] }), 'enable').detail,
    ).toBe("Can't enable Tasks: it needs Notes, which is not enabled.");
    expect(
      run(conflict('plugin_requires_disabled', { requires: ['notes', 'crm'] }), 'enable').detail,
    ).toBe("Can't enable Tasks: it needs Notes and CRM, which are not enabled.");
    expect(run(conflict('plugin_requires_disabled'), 'enable').detail).toBe(
      "Can't enable Tasks: it needs other plugins, which are not enabled.",
    );
  });

  it.each([
    ['plugin_core', 'Tasks is a core plugin and never changes state.'],
    ['plugin_not_removable', "Tasks can't be removed yet. Disable it instead."],
    ['plugin_invalid_state', 'Tasks changed while you were looking. Reload and try again.'],
    ['plugin_not_in_maintenance', 'Purge starts from maintenance. Remove the plugin first.'],
    [
      'plugin_purge_unsupported',
      "Tasks has no purge handler yet, so its data can't be proven deleted. Purge is not available for it yet.",
    ],
    [
      'plugin_purge_safeguards_unavailable',
      'The privacy checks could not run, so nothing was purged. Try again.',
    ],
  ])('%s', (code, detail) => {
    const r = run(conflict(code), 'purge');
    expect(r.detail).toBe(detail);
    expect(r.blockers).toEqual(code.startsWith('plugin_purge_') ? [detail] : []);
  });

  it('keys by module_code first, then by code', () => {
    const e = status('conflict', 'plugin_core', 409);
    expect(run(e).detail).toBe('Tasks is a core plugin and never changes state.');
    const both = conflict('plugin_not_removable');
    expect(run(both).detail).toBe("Tasks can't be removed yet. Disable it instead.");
  });
});

describe('pluginErrorMessage: purge blockers', () => {
  it('privacy_request_open with and without a count', () => {
    const a = run(
      conflict('privacy_request_open', { blockers: [{ code: 'privacy_request_open', count: 2 }] }),
      'purge',
    );
    expect(a.detail).toBe(
      "A privacy request that may touch Tasks's data is open (2). Finish it first.",
    );
    expect(a.blockers).toEqual([a.detail]);
    const b = run(conflict('privacy_request_open'), 'purge');
    expect(b.detail).toBe(
      "A privacy request that may touch Tasks's data is open. Finish it first.",
    );
    expect(b.blockers).toEqual([b.detail]);
  });

  it('plugin_legal_hold with and without a count', () => {
    expect(
      run(
        conflict('plugin_legal_hold', { blockers: [{ code: 'plugin_legal_hold', count: 1 }] }),
        'purge',
      ).detail,
    ).toBe("A legal hold applies to Tasks's data (1). Purge stays blocked until it is released.");
    expect(run(conflict('plugin_legal_hold'), 'purge').detail).toBe(
      "A legal hold applies to Tasks's data. Purge stays blocked until it is released.",
    );
  });

  it('plugin_external_deletion_pending with store and count, and with neither', () => {
    expect(
      run(
        conflict('plugin_external_deletion_pending', {
          blockers: [
            { code: 'plugin_external_deletion_pending', count: 40, store: 'object-store' },
          ],
        }),
        'purge',
      ).detail,
    ).toBe('Cleanup in object-store is still pending (40 objects). Try again when it finishes.');
    expect(run(conflict('plugin_external_deletion_pending'), 'purge').detail).toBe(
      'Cleanup in an external store is still pending. Try again when it finishes.',
    );
  });

  it('lists ALL blockers, not only the first', () => {
    const r = run(
      conflict('privacy_request_open', {
        blockers: [
          { code: 'privacy_request_open', count: 2 },
          { code: 'plugin_legal_hold', count: 1 },
          { code: 'plugin_external_deletion_pending', count: 3, store: 'archive' },
        ],
      }),
      'purge',
    );
    expect(r.title).toBe("Couldn't purge Tasks");
    expect(r.detail).toBe('Tasks cannot be purged yet: 3 things block it.');
    expect(r.blockers).toEqual([
      "A privacy request that may touch Tasks's data is open (2). Finish it first.",
      "A legal hold applies to Tasks's data (1). Purge stays blocked until it is released.",
      'Cleanup in archive is still pending (3 objects). Try again when it finishes.',
    ]);
  });

  it('shows an unknown blocker code as is and ignores malformed entries', () => {
    const r = run(
      conflict('privacy_request_open', {
        blockers: [{ code: 'something_new' }, 'junk', { count: 4 }, null],
      }),
      'purge',
    );
    expect(r.blockers).toEqual(['something_new']);
    expect(r.detail).toBe('something_new');
  });
});

describe('pluginErrorMessage: fallbacks', () => {
  it.each([
    ['plugin_unavailable', undefined],
    ['not_found', undefined],
    ['anything', 'plugin_unavailable'],
  ])('404 (%s, module_code %s) says it is gone', (code, moduleCode) => {
    expect(run(status('not_found', code, 404, moduleCode)).detail).toBe(
      'Tasks is not installed any more.',
    );
  });

  it('403 forbidden asks for admin rights', () => {
    expect(run(status('forbidden', 'forbidden', 403)).detail).toBe(
      'You need admin rights to change plugins.',
    );
  });

  it('uses the shell write-error message for 5xx, network, offline and unknown errors', () => {
    expect(run(status('server', 'internal', 500)).detail).toBe(
      "Couldn't switch off Tasks. Try again.",
    );
    expect(
      run(new ApiError({ kind: 'network', status: 0, message: 'down' }), 'enable').detail,
    ).toBe("Couldn't enable Tasks. Try again.");
    expect(run(ApiError.offline(), 'remove').detail).toBe(
      "Offline: couldn't remove Tasks. Nothing was sent.",
    );
    expect(run(new Error('boom'), 'purge').detail).toBe("Couldn't purge Tasks. Try again.");
    expect(run('weird').blockers).toEqual([]);
  });

  it('an unknown conflict code falls through to the generic message', () => {
    expect(run(conflict('plugin_new_thing')).detail).toBe("Couldn't switch off Tasks. Try again.");
  });

  it('uses the plugin id when the plugin has no name entry', () => {
    const e = conflict('plugin_required_by', { required_by: ['crm'] });
    const r = pluginErrorMessage(e, 'disable', { id: 'x', name: '' }, new Map());
    expect(r.detail).toBe("Can't switch off x: crm requires it. Switch those off first.");
  });
});

describe('pluginErrorMessage: whether the outcome is known', () => {
  it.each([
    ['a 409 conflict', conflict('plugin_invalid_state')],
    ['a 409 purge blocker', conflict('plugin_legal_hold')],
    ['a 403', status('forbidden', 'forbidden', 403)],
    ['a 404', status('not_found', 'not_found', 404)],
    ['a 422', status('validation', 'validation_failed', 422)],
    ['the offline guard', ApiError.offline()],
    ['the maintenance guard', new ApiError({ kind: 'maintenance', status: 0 })],
  ])('%s is a refusal: nothing was changed', (_name, error) => {
    expect(run(error, 'purge').uncertain).toBe(false);
  });

  it.each([
    ['a 500', status('server', 'internal', 500)],
    ['a 502', status('server', 'bad_gateway', 502)],
    ['a network failure', new ApiError({ kind: 'network', status: 0, message: 'down' })],
    ['an unknown error', new Error('boom')],
    ['a thrown string', 'weird'],
  ])('%s may have gone through: the result is uncertain', (_name, error) => {
    expect(run(error, 'purge').uncertain).toBe(true);
  });
});

describe('pluginErrorMessage: foundation plugins', () => {
  it('plugin_dependents_changed names the current list and says nothing changed', () => {
    const r = run(conflict('plugin_dependents_changed', { dependents: ['crm', 'boards'] }));
    expect(r.title).toBe("Couldn't switch off Tasks");
    expect(r.detail).toBe(
      'The plugins that need Tasks changed while you were looking: CRM and Boards. Check the new list and confirm again.',
    );
    expect(r.uncertain).toBe(false);
  });

  it('plugin_dependents_changed with an empty list stays readable', () => {
    expect(run(conflict('plugin_dependents_changed', { dependents: [] })).detail).toBe(
      'The plugins that need Tasks changed while you were looking. Check the new list and confirm again.',
    );
  });

  it('plugin_requirements_changed names what is now needed', () => {
    const r = run(conflict('plugin_requirements_changed', { requires: ['notes'] }), 'enable');
    expect(r.title).toBe("Couldn't enable Tasks");
    expect(r.detail).toBe(
      'What Tasks needs changed while you were looking. It now needs Notes switched on first. Check the new list and confirm again.',
    );
    expect(r.uncertain).toBe(false);
  });

  it('plugin_dependents_not_purged names the plugins to purge first', () => {
    const one = run(conflict('plugin_dependents_not_purged', { dependents: ['crm'] }), 'purge');
    expect(one.detail).toBe(
      "Can't purge Tasks: CRM needs it and is not purged yet. Purge it first.",
    );
    expect(one.blockers).toEqual([]);
    const two = run(
      conflict('plugin_dependents_not_purged', { dependents: ['crm', 'boards'] }),
      'purge',
    );
    expect(two.detail).toBe(
      "Can't purge Tasks: CRM and Boards need it and are not purged yet. Purge them first.",
    );
  });

  it('plugin_cascade_unsupported says the plugin is not a foundation', () => {
    const r = run(status('validation', 'validation_failed', 422, 'plugin_cascade_unsupported'));
    expect(r.detail).toBe(
      "Tasks isn't a foundation plugin, so the plugins that need it can't be switched off with it.",
    );
    expect(r.uncertain).toBe(false);
  });
});

describe('changedList', () => {
  it('reads the current list from a changed answer', () => {
    expect(
      changedList(conflict('plugin_dependents_changed', { dependents: ['crm', 'boards'] })),
    ).toEqual({ code: 'plugin_dependents_changed', ids: ['crm', 'boards'] });
    expect(changedList(conflict('plugin_requirements_changed', { requires: ['notes'] }))).toEqual({
      code: 'plugin_requirements_changed',
      ids: ['notes'],
    });
  });

  it('is null for any other error', () => {
    expect(changedList(conflict('plugin_required_by', { required_by: ['crm'] }))).toBeNull();
    expect(changedList(new Error('boom'))).toBeNull();
  });
});
