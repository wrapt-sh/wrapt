import { describe, expect, it } from 'vitest';
import { forceMockUndoRefusal, resetMockDirectory } from './directory';
import { mockState, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockDirectory);

interface PeekBody {
  merges: { merge_id: string; undo_until?: string; from: { ref: string } }[];
  candidates: unknown;
}
const peek = async (ref: string) => (await (await request(`directory/${ref}`)).json()) as PeekBody;

describe('the Directory mock', () => {
  it('gives an admin an undoable merge into C-12 and P-214', async () => {
    const company = await peek('C-12');
    expect(company.merges).toHaveLength(1);
    expect(Date.parse(company.merges[0]?.undo_until ?? '')).toBeGreaterThan(Date.now());
    expect((await peek('P-214')).merges).toHaveLength(1);
    expect((await request('directory/C-999')).status).toBe(404);
  });

  it('shows a member no undo_until and no candidates', async () => {
    const member = mockState.users.find((u) => u.role !== 'admin');
    expect(member).toBeDefined();
    startMockSession(member?.id ?? tom);
    const body = await peek('C-12');
    expect(body.merges[0]).toBeDefined();
    expect(body.merges[0]?.undo_until).toBeUndefined();
    expect(body.candidates).toBeNull();
    const merge = body.merges[0]?.merge_id;
    expect((await request('directory/C-12:unmerge', 'POST', { merge_id: merge })).status).toBe(403);
  });

  it('removes the merge on unmerge; a second call is 409 already_undone', async () => {
    const merge = (await peek('C-12')).merges[0]?.merge_id;
    const done = await request('directory/C-12:unmerge', 'POST', { merge_id: merge });
    expect(done.status).toBe(200);
    expect(await done.json()).toMatchObject({ from_ref: 'C-31', into_ref: 'C-12' });
    expect((await peek('C-12')).merges).toEqual([]);
    const again = await request('directory/C-12:unmerge', 'POST', { merge_id: merge });
    expect(again.status).toBe(409);
    expect(await again.json()).toMatchObject({ reason: 'already_undone' });
  });

  it('can be told to refuse with another reason', async () => {
    const merge = (await peek('C-12')).merges[0]?.merge_id;
    forceMockUndoRefusal('unmerge_window_closed');
    const refused = await request('directory/C-12:unmerge', 'POST', { merge_id: merge });
    expect(await refused.json()).toMatchObject({ reason: 'unmerge_window_closed' });
    expect((await peek('C-12')).merges).toHaveLength(1);
  });

  it('serves the purge preview: numbers for crm, null for notes', async () => {
    const crm = (await (await request('plugins/crm/purge-preview')).json()) as {
      directory: { people_deleted: number; organizations_deleted: number };
    };
    expect(crm.directory).toMatchObject({ people_deleted: 1204, organizations_deleted: 288 });
    expect(await (await request('plugins/notes/purge-preview')).json()).toEqual({
      plugin: 'notes',
      directory: null,
    });
  });

  it('resets', async () => {
    const merge = (await peek('P-214')).merges[0]?.merge_id;
    await request('directory/P-214:unmerge', 'POST', { merge_id: merge });
    resetMockDirectory();
    expect((await peek('P-214')).merges).toHaveLength(1);
  });
});
