import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockThreads } from '@/mocks/threads';
import { storedZipBytes } from '@/mocks/zip-testing';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Admin > Skills (ADR-0094, mockup `skillsBody`, `drawerSkill`, `MODALS.skill`, `MODALS['skill-del']`):
 * the table of built-in and library skills, the drawer with the rendered SKILL.md, files and
 * history, the editor, the folder and zip imports, and the delete confirmation.
 */
setupThreadsWorld();

const URL = '/admin/threads.skills';
const rowOf = async (name: string) => {
  const table = await screen.findByRole('table');
  const row = within(table)
    .getAllByRole('row')
    .find((r) => within(r).queryByText(name) !== null);
  if (!row) throw new Error(`no row ${name}`);
  return { row, ...within(row) };
};
const skill = (name: string) => {
  const found = [...mockThreads.skills.values()].find((k) => k.name === name);
  if (!found) throw new Error(name);
  return found;
};
const lastWrite = () => mockThreads.writes.at(-1);
const drawerOf = (name: string) => screen.findByRole('dialog', { name });
const openDrawer = async (name: string) => {
  const user = userEvent.setup();
  await user.click((await rowOf(name)).row);
  return { user, drawer: within(await drawerOf(name)) };
};

describe('the table', () => {
  it('lists library skills first, then the built-ins, each by name', async () => {
    await open(URL);
    expect(await screen.findByText(/Instructions agents load on a thread/)).toBeVisible();
    const headers = within(await screen.findByRole('table')).getAllByRole('columnheader');
    expect(headers.map((h) => h.textContent)).toEqual([
      'Name',
      'Description',
      'Source',
      'Version',
      'Updated',
    ]);
    const names = within(await screen.findByRole('table'))
      .getAllByRole('row')
      .slice(1)
      .map((r) => within(r).getAllByRole('cell')[0]?.textContent);
    expect(names).toEqual([
      'incident-summary',
      'pr-checklist',
      'release-notes',
      'campaigns-plan',
      'wrapt-context',
      'wrapt-writes',
    ]);
  });

  it('tags the source and shows the version; a built-in has no version', async () => {
    await open(URL);
    const lib = await rowOf('release-notes');
    expect(lib.getByText('library')).toBeVisible();
    expect(lib.getByText('v3')).toBeVisible();
    expect(
      lib.getByText('Turn merged pull requests into customer-facing release notes'),
    ).toBeVisible();
    const built = await rowOf('wrapt-context');
    expect(built.getByText('built-in')).toBeVisible();
    expect(built.queryByText(/^v\d/)).toBeNull();
  });

  it('puts New skill in the view bar for administrators', async () => {
    await open(URL);
    expect(await screen.findByRole('button', { name: 'New skill' })).toBeVisible();
  });

  it('is for admins only', async () => {
    await open(URL, { user: 1 });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'New skill' })).toBeNull();
  });
});

describe('the drawer', () => {
  it('shows the rendered SKILL.md, the files and the history of a library skill', async () => {
    await open(URL);
    const { drawer } = await openDrawer('release-notes');
    expect(await drawer.findByRole('heading', { name: 'Release notes' })).toBeVisible();
    // The frontmatter is not part of the rendered text.
    expect(drawer.queryByText(/^description:/)).toBeNull();
    expect(
      drawer.getByText('Use this skill when asked to draft release notes for a version.'),
    ).toBeVisible();
    expect(drawer.getByText('v3', { selector: 'dd' })).toBeVisible();
    expect(drawer.getAllByText(/Maya Lind/).length).toBeGreaterThan(0);
    // SKILL.md is both the eyebrow of the rendered text and the first file.
    expect(drawer.getAllByText('SKILL.md')).toHaveLength(2);
    // The file list; the rendered text can also mention a path.
    for (const path of ['scripts/merged-prs.sh', 'templates/release-notes.md'])
      expect(drawer.getAllByText(path, { selector: 'span' })[0]).toBeVisible();
    expect(await drawer.findByText(/Drop ticket ids from the output/)).toBeVisible();
    expect(drawer.getByText('Current')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Restore v2' })).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Restore v1' })).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Restore v3' })).toBeNull();
    expect(drawer.getByRole('button', { name: 'Edit' })).toBeEnabled();
    expect(drawer.getByRole('button', { name: 'Delete' })).toBeVisible();
  });

  it('shows a built-in read-only: a lock note, no files, no history, no write buttons', async () => {
    await open(URL);
    const { drawer } = await openDrawer('wrapt-context');
    expect(
      await drawer.findByText(
        /Built-in skills ship with the thread image and cannot be edited here/,
      ),
    ).toBeVisible();
    expect(drawer.getByText('Wrapt plugin')).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Edit' })).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Delete' })).toBeNull();
    expect(drawer.queryByText('Version history')).toBeNull();
    expect(drawer.queryByText('SKILL.md')).toBeNull();
  });

  it('restores an old version as a new one, with If-Match', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Restore v1' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: `/api/v1/threads/skills/${skill('release-notes').id}/versions/1:restore`,
        ifMatch: '"3"',
      });
    });
    expect(await drawer.findByText(/Restored v1: First version/)).toBeVisible();
    expect(drawer.getByText('v4', { selector: 'dd' })).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Restore v4' })).toBeNull();
  });

  it('closes with Close', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('pr-checklist');
    await user.click(drawer.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('Edit', () => {
  const editor = async () =>
    within(await screen.findByRole('dialog', { name: 'Edit release-notes' }));

  it('splits SKILL.md into description and instructions, and keeps the name fixed', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Edit' }));
    const d = await editor();
    expect(d.getByLabelText('Name')).toHaveValue('release-notes');
    expect(d.getByLabelText('Name')).toHaveAttribute('readonly');
    expect(d.getByLabelText('Description')).toHaveValue(
      'Turn merged pull requests into customer-facing release notes',
    );
    const body = d.getByLabelText<HTMLTextAreaElement>('SKILL.md');
    expect(body.value.startsWith('# Release notes')).toBe(true);
    expect(body.value).not.toContain('name: release-notes');
    expect(d.getByText(/Saving creates version v4/)).toBeVisible();
    expect(d.getByText('scripts/merged-prs.sh')).toBeVisible();
    expect(d.getByRole('button', { name: 'Save new version' })).toBeVisible();
    expect(d.queryByRole('button', { name: 'Import zip' })).toBeNull();
  });

  it('saves the files as the next version, with the description in the frontmatter', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Edit' }));
    const d = await editor();
    const description = d.getByLabelText('Description');
    await user.clear(description);
    await user.type(description, 'Draft the notes: short and plain');
    await user.type(d.getByLabelText('Change note'), 'Plainer words');
    await user.click(d.getByRole('button', { name: 'Remove scripts/merged-prs.sh' }));
    await user.click(d.getByRole('button', { name: 'Save new version' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'PATCH',
        path: `/api/v1/threads/skills/${skill('release-notes').id}`,
        ifMatch: '"3"',
      });
    });
    const body = lastWrite()?.body as {
      files: { path: string; content: string }[];
      change_note: string;
    };
    expect(body.change_note).toBe('Plainer words');
    expect(body.files.map((f) => f.path)).toEqual(['SKILL.md', 'templates/release-notes.md']);
    expect(
      body.files[0]?.content.startsWith(
        '---\nname: release-notes\ndescription: "Draft the notes: short and plain"\n---\n\n# Release notes',
      ),
    ).toBe(true);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Edit release-notes' })).toBeNull();
    });
    // The drawer shows the new version.
    const shown = within(await drawerOf('release-notes'));
    expect(await shown.findByText('v4', { selector: 'dd' })).toBeVisible();
    expect(await shown.findByText(/Plainer words/)).toBeVisible();
    expect(skill('release-notes').versions[0]?.description).toBe(
      'Draft the notes: short and plain',
    );
  });

  it('asks for a description before it sends anything', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Edit' }));
    const d = await editor();
    await user.clear(d.getByLabelText('Description'));
    await user.click(d.getByRole('button', { name: 'Save new version' }));
    expect(await d.findByText('Describe when the agent should use it.')).toBeVisible();
    expect(mockThreads.writes).toHaveLength(0);
  });

  it('says on 412 that the skill changed', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Edit' }));
    const d = await editor();
    skill('release-notes').version += 1;
    await user.click(d.getByRole('button', { name: 'Save new version' }));
    expect(
      await d.findByText('This skill changed; close this dialog and open it again.'),
    ).toBeVisible();
  });
});

describe('New skill', () => {
  const opened = async () => {
    const user = userEvent.setup();
    await open(URL);
    await user.click(await screen.findByRole('button', { name: 'New skill' }));
    const d = within(await screen.findByRole('dialog', { name: 'New skill' }));
    return { user, d };
  };
  const folderFile = (path: string, content: string) => {
    const file = new File([content], path.split('/').at(-1) ?? path, { type: 'text/plain' });
    Object.defineProperty(file, 'webkitRelativePath', { value: path });
    return file;
  };

  it('creates a skill from a name, a description and the instructions', async () => {
    const { user, d } = await opened();
    expect(d.getByText(/Saving creates version v1/)).toBeVisible();
    await user.type(d.getByLabelText('Name'), 'weekly-digest');
    await user.type(d.getByLabelText('Description'), 'Post the weekly digest');
    await user.type(d.getByLabelText('SKILL.md'), '# Digest');
    await user.click(d.getByRole('button', { name: 'Create skill' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'POST', path: '/api/v1/threads/skills' });
    });
    expect(lastWrite()?.body).toEqual({
      name: 'weekly-digest',
      files: [
        {
          path: 'SKILL.md',
          content: '---\nname: weekly-digest\ndescription: Post the weekly digest\n---\n\n# Digest',
          executable: false,
        },
      ],
    });
    // The new skill's drawer opens, and it is in the table.
    const shown = within(await drawerOf('weekly-digest'));
    expect(await shown.findByText('First version')).toBeVisible();
    await user.click(shown.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'weekly-digest' })).toBeNull();
    });
    expect(await rowOf('weekly-digest')).toBeTruthy();
  });

  it('checks the name and the description in the browser', async () => {
    const { user, d } = await opened();
    await user.type(d.getByLabelText('Name'), 'Weekly Digest');
    await user.click(d.getByRole('button', { name: 'Create skill' }));
    expect(
      await d.findByText('Name the skill in lower case with dashes, like release-notes.'),
    ).toBeVisible();
    expect(d.getByText('Describe when the agent should use it.')).toBeVisible();
    expect(mockThreads.writes).toHaveLength(0);
  });

  it('shows the server’s 409 under the name and a 422 pointer under SKILL.md', async () => {
    const { user, d } = await opened();
    await user.type(d.getByLabelText('Name'), 'pr-checklist');
    await user.type(d.getByLabelText('Description'), 'Twice');
    await user.click(d.getByRole('button', { name: 'Create skill' }));
    expect(await d.findByText('A skill with this name already exists.')).toBeVisible();
    await user.clear(d.getByLabelText('Name'));
    await user.type(d.getByLabelText('Name'), 'long-one');
    await user.clear(d.getByLabelText('Description'));
    await user.click(d.getByLabelText('Description'));
    await user.paste('x'.repeat(1025));
    await user.click(d.getByRole('button', { name: 'Create skill' }));
    expect(await d.findByText('The description has at most 1,024 characters.')).toBeVisible();
    expect(screen.getByRole('dialog', { name: 'New skill' })).toBeVisible();
  });

  it('imports a folder read in the browser: fills the fields and keeps the other files', async () => {
    const { user, d } = await opened();
    const input = d.getByLabelText<HTMLInputElement>('Skill folder');
    expect(input).toHaveAttribute('webkitdirectory');
    await user.upload(input, [
      folderFile(
        'weekly-digest/SKILL.md',
        '---\nname: weekly-digest\ndescription: Post the digest\n---\n\n# Digest\n',
      ),
      folderFile('weekly-digest/scripts/run.sh', '#!/bin/sh\necho hi\n'),
      folderFile('weekly-digest/.DS_Store', 'junk'),
    ]);
    expect(await d.findByText('Imported 2 files from the folder.')).toBeVisible();
    expect(d.getByLabelText('Name')).toHaveValue('weekly-digest');
    expect(d.getByLabelText('Description')).toHaveValue('Post the digest');
    expect(d.getByLabelText<HTMLTextAreaElement>('SKILL.md').value).toBe('# Digest\n');
    expect(d.getByText('scripts/run.sh')).toBeVisible();
    await user.click(d.getByRole('button', { name: 'Create skill' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'POST', path: '/api/v1/threads/skills' });
    });
    const files = (lastWrite()?.body as { files: { path: string; executable: boolean }[] }).files;
    expect(files.map((f) => [f.path, f.executable])).toEqual([
      ['SKILL.md', false],
      ['scripts/run.sh', true],
    ]);
  });

  it('refuses a folder without SKILL.md', async () => {
    const { user, d } = await opened();
    await user.upload(d.getByLabelText('Skill folder'), [folderFile('x/notes.md', 'hi')]);
    expect(await d.findByText('The folder needs a SKILL.md at its top.')).toBeVisible();
  });

  it('imports a zip: base64 to POST /skills:import, then opens the new skill', async () => {
    const { d } = await opened();
    const bytes = storedZipBytes([
      [
        'weekly-digest/SKILL.md',
        '---\nname: weekly-digest\ndescription: Post the digest\n---\n\n# Digest\n',
      ],
    ]);
    const zip = new File([bytes as BlobPart], 'weekly-digest.zip', { type: 'application/zip' });
    fireEvent.change(d.getByLabelText('Skill zip'), { target: { files: [zip] } });
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'POST', path: '/api/v1/threads/skills:import' });
    });
    const body = lastWrite()?.body as { zip_base64: string; name?: string };
    expect(body.zip_base64).toBe(btoa(String.fromCharCode(...bytes)));
    expect(body).not.toHaveProperty('name');
    expect(await drawerOf('weekly-digest')).toBeVisible();
    expect(skill('weekly-digest').versions).toHaveLength(1);
  });

  it('shows the 422 of a file that is not a zip', async () => {
    const { d } = await opened();
    const bad = new File(['nope'], 'nope.zip', { type: 'application/zip' });
    fireEvent.change(d.getByLabelText('Skill zip'), { target: { files: [bad] } });
    expect(await d.findByText('That is not a zip file.')).toBeVisible();
  });
});

describe('Delete', () => {
  it('names the projects that lose the skill and the versions that go, then deletes', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Delete' }));
    const confirm = within(await screen.findByRole('dialog', { name: 'Delete release-notes?' }));
    expect(
      await confirm.findByText(/Used by Default; it is removed from their skillsets\./),
    ).toBeVisible();
    expect(
      confirm.getByText(/All 3 versions are deleted\. Running threads keep their copy\./),
    ).toBeVisible();
    await user.click(confirm.getByRole('button', { name: 'Delete skill' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'DELETE',
        path: `/api/v1/threads/skills/${skill('release-notes').id}`,
      });
    });
    // The toast is a dialog too: look for the confirmation and the drawer by name.
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Delete release-notes?' })).toBeNull();
      expect(screen.queryByRole('dialog', { name: 'release-notes' })).toBeNull();
    });
    await waitFor(() => {
      expect(screen.queryByText('release-notes')).toBeNull();
    });
    expect(mockThreads.projects.size).toBeGreaterThan(0);
  });

  it('names no project for a skill no skillset uses', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('incident-summary');
    await user.click(await drawer.findByRole('button', { name: 'Delete' }));
    const confirm = within(await screen.findByRole('dialog', { name: 'Delete incident-summary?' }));
    expect(await confirm.findByText(/^All \d+ versions? (is|are) deleted\./)).toBeVisible();
    expect(confirm.queryByText(/Used by/)).toBeNull();
  });

  it('skips a project with Threads off and still names the others', async () => {
    const entry = (slug: string, name: string, modulesOff: string[]) => ({
      project: { slug, name },
      role: 'admin',
      modules_off: modulesOff,
    });
    server.use(
      http.get('/api/v1/projects', () =>
        HttpResponse.json({
          items: [entry('default', 'Default', []), entry('halcyon', 'Halcyon', ['threads'])],
        }),
      ),
      http.get('/api/v1/threads/skillsets/halcyon', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/project.module_disabled',
            title: 'project.module_disabled',
            status: 404,
          },
          { status: 404, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    await open(URL);
    const { user, drawer } = await openDrawer('release-notes');
    await user.click(await drawer.findByRole('button', { name: 'Delete' }));
    const confirm = within(await screen.findByRole('dialog', { name: 'Delete release-notes?' }));
    expect(
      await confirm.findByText(/Used by Default; it is removed from their skillsets\./),
    ).toBeVisible();
  });

  it('keeps the skill when the person cancels', async () => {
    await open(URL);
    const { user, drawer } = await openDrawer('pr-checklist');
    await user.click(await drawer.findByRole('button', { name: 'Delete' }));
    const confirm = within(await screen.findByRole('dialog', { name: 'Delete pr-checklist?' }));
    await user.click(confirm.getByRole('button', { name: 'Cancel' }));
    expect(mockThreads.writes).toHaveLength(0);
    expect(skill('pr-checklist').deleted_at).toBeNull();
  });
});
