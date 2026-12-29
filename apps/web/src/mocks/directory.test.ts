import { describe, expect, it } from 'vitest';
import type { DirectoryPeek } from '@/shell/directory/directory-api';
import { forceMockMergeRefusal, forceMockUndoRefusal, resetMockDirectory } from './directory';
import { resetMockPlugins, setMockPluginState } from './plugins';
import { mockState, startMockSession } from './state';
import { gwen, mockServer, request, tom } from './test-helpers';

mockServer(() => {
  resetMockDirectory();
  resetMockPlugins();
});

type PeekBody = DirectoryPeek;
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

  it('gives the whole person and organization, and hides what Revenue states from a member', async () => {
    const person = await peek('P-214');
    expect(person.known_to.map((k) => k.name)).toEqual(['CRM', 'Web Analytics', 'Meetings']);
    expect(person.relations[0]?.target).toEqual({ ref: 'C-12', name: 'Northwind Trading' });
    expect(person.candidates).toMatchObject([{ ref: 'P-301' }]);
    const company = await peek('C-12');
    expect(company.people.map((p) => p.ref)).toEqual(['P-214', 'P-233']);
    expect(company.sections[0]).toMatchObject({ title: 'Billing', available: true });
    startMockSession(tom);
    const seen = await peek('C-12');
    expect(seen.sections).toEqual([]);
    expect(seen.identifiers[1]).toMatchObject({ value: null, hidden: { needs: ['revenue'] } });
  });

  it('merges with the choices, and the undo brings both back as they were', async () => {
    const done = await request('directory/P-301:merge', 'POST', {
      from: 'P-214',
      choices: { primary_email: 'from' },
    });
    expect(done.status).toBe(200);
    const { merge_id } = (await done.json()) as { merge_id: string };
    const survivor = await peek('P-301');
    expect(survivor.identifiers[0]).toMatchObject({
      value: 'maya.okafor@northwind.example',
      primary: true,
    });
    expect(survivor.merges).toHaveLength(1);
    expect((await request('directory/P-214')).status).toBe(404);
    expect(await (await request('refs/P-214')).json()).toMatchObject({
      state: 'merged',
      canonical_ref: 'P-301',
    });
    const again = await request('directory/P-301:merge', 'POST', { from: 'P-214' });
    expect(await again.json()).toMatchObject({ reason: 'status' });
    await request('directory/P-301:unmerge', 'POST', { merge_id });
    expect((await peek('P-301')).identifiers).toHaveLength(1);
    expect((await peek('P-214')).name).toBe('Maya Okafor');
  });

  it('refuses a merge as told, and always for a member', async () => {
    forceMockMergeRefusal('acl_mismatch');
    const refused = await request('directory/P-214:merge', 'POST', { from: 'P-301' });
    expect(await refused.json()).toMatchObject({ status: 409, reason: 'acl_mismatch' });
    startMockSession(tom);
    expect((await request('directory/P-214:merge', 'POST', { from: 'P-301' })).status).toBe(403);
  });

  it('opens a contact in the CRM while it is on and has it, else in the panel', async () => {
    const url = async (ref: string) =>
      ((await (await request(`refs/${ref}`)).json()) as { url: string | null }).url;
    expect(await url('C-12')).toBe('/crm/companies/C-12');
    expect(await url('P-214')).toBe('/?peek=P-214');
    setMockPluginState('crm', 'disabled');
    expect(await url('C-12')).toBe('/?peek=C-12');
    // Only the CRM knows C-1.
    expect(await url('C-1')).toBeNull();
    startMockSession(gwen);
    expect(await url('P-214')).toBeNull();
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
