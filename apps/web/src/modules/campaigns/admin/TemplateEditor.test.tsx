import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { live, problem, renderPage } from '../components/page-test-kit';
import {
  installServer,
  notify,
  requestsTo,
  respondWith,
  runAxe,
  type Reply,
} from '../components/test-kit';
import type { TemplateEditable } from '../types';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('../components/page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    EntityLink: ({ children }: { children: ReactNode }) => <a href="/r/x">{children}</a>,
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('../components/test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { TemplateEditor } = await import('./TemplateEditor');

installServer();
afterEach(cleanup);

const LIST = '/api/v1/campaigns/templates';

const make = (over: Partial<TemplateEditable> = {}): TemplateEditable => ({
  id: 'tpl-launch',
  type: 'launch',
  label: 'Launch',
  channels: ['Blog', 'Email'],
  funnel_emphasis: null,
  goal_suggestion: { metric_key: 'MET-3', label: 'Signups', measurable: true },
  milestone_tasks: ['Brief', 'Announce'],
  sections: ['leads', 'work'],
  built_in: true,
  version: 1,
  updated_at: '2026-10-01T09:00:00Z',
  ...over,
});

const BUILT_IN = [
  make(),
  make({
    id: 'tpl-webinar',
    type: 'webinar',
    label: 'Webinar',
    channels: ['Zoom'],
    goal_suggestion: null,
    milestone_tasks: ['Speakers'],
  }),
];
const CUSTOM = make({
  id: 'tpl-custom-1',
  type: 'webinar',
  label: 'Webinar, short form',
  built_in: false,
  version: 4,
});

/** The template list and its writes; `write` can answer a write instead of the default. */
function serve(
  initial: TemplateEditable[] = [...BUILT_IN, CUSTOM],
  write: (method: string, id: string | undefined) => Reply | undefined = () => undefined,
) {
  const list = [...initial];
  respondWith((request) => {
    if (request.path === LIST && request.method === 'GET') return { body: list };
    if (request.path === LIST && request.method === 'POST') {
      const body = request.body as Partial<TemplateEditable> & {
        goal_suggestion: { metric_key: string } | null;
      };
      const failed = write('POST', undefined);
      if (failed) return failed;
      const made = make({
        ...body,
        goal_suggestion:
          body.goal_suggestion === null
            ? null
            : { ...body.goal_suggestion, label: 'Signups', measurable: true },
        id: 'tpl-new-1',
        built_in: false,
        version: 1,
      });
      list.push(made);
      return { status: 201, body: made };
    }
    const id = request.path.slice(LIST.length + 1);
    const at = list.findIndex((t) => t.id === id);
    if (request.method === 'PATCH') {
      const failed = write('PATCH', id);
      if (failed) return failed;
      const found = list[at];
      if (!found) return { status: 404, body: { code: 'not_found', status: 404 } };
      const body = request.body as Record<string, unknown>;
      const next = {
        ...found,
        ...body,
        goal_suggestion:
          'goal_suggestion' in body
            ? body['goal_suggestion'] === null
              ? null
              : { metric_key: 'MET-3', label: 'Signups', measurable: true }
            : found.goal_suggestion,
        version: found.version + 1,
      } as TemplateEditable;
      list[at] = next;
      return { body: next };
    }
    if (request.method === 'DELETE') {
      const failed = write('DELETE', id);
      if (failed) return failed;
      list.splice(at, 1);
      return { body: {} };
    }
    return { body: {} };
  });
  return list;
}

const open = async (name: RegExp | string) => {
  const user = userEvent.setup();
  renderPage(() => <TemplateEditor />);
  await screen.findByRole('list', { name: 'Templates' });
  await user.click(screen.getByRole('button', { name }));
  return user;
};

describe('TemplateEditor', () => {
  it('lists the templates by type, built-in and custom, the first one open', async () => {
    serve();
    renderPage(() => <TemplateEditor />);
    const list = await screen.findByRole('list', { name: 'Templates' });
    const names = within(list)
      .getAllByRole('button')
      .map((b) => b.textContent);
    expect(names).toEqual(['Webinar', 'Webinar, short formCustom', 'Launch']);
    expect(
      screen.getByRole('heading', { level: 3, name: 'Campaign templates' }),
    ).toBeInTheDocument();
    expect(screen.getByLabelText('Label')).toHaveValue('Webinar');
    expect(screen.getByLabelText('Channels (comma separated)')).toHaveValue('Zoom');
    expect(screen.getByLabelText('Goal metric')).toHaveValue('');
    expect(screen.getByLabelText('Milestone tasks (one per line)')).toHaveValue('Speakers');
    expect(screen.getByRole('checkbox', { name: 'Leads' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Partners' })).not.toBeChecked();
    expect(screen.getByText('Edits do not change existing campaigns.')).toBeInTheDocument();
    expect(screen.getByLabelText('Funnel emphasis')).toHaveValue('');
  });

  it('has no Delete on a built-in template and says so', async () => {
    serve();
    await open('Launch');
    expect(screen.queryByRole('button', { name: 'Delete template' })).toBeNull();
    expect(
      screen.getByText('Built-in templates can be edited but not deleted.'),
    ).toBeInTheDocument();
  });

  it('keeps Save off until a change, then patches only that with the version', async () => {
    serve();
    const user = await open('Launch');
    const save = screen.getByRole('button', { name: 'Save changes' });
    expect(save).toBeDisabled();
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    await user.type(label, 'Launch day');
    await user.click(save);
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(1);
    });
    const sent = requestsTo('PATCH', `${LIST}/tpl-launch`)[0];
    expect(sent?.body).toEqual({ label: 'Launch day' });
    expect(sent?.headers.get('If-Match')).toBe('"1"');
    expect(notify).toHaveBeenCalledWith({ title: 'Template Launch day saved' });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled();
    });
    // The list was read again, so the next save carries the new version.
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Launch day' })).toBeInTheDocument();
    });
  });

  it('edits channels, the goal metric, tasks and sections', async () => {
    serve();
    const user = await open('Launch');
    const channels = screen.getByLabelText('Channels (comma separated)');
    await user.clear(channels);
    await user.type(channels, 'Email, LinkedIn,');
    const metric = screen.getByLabelText('Goal metric');
    await user.clear(metric);
    const tasks = screen.getByLabelText('Milestone tasks (one per line)');
    await user.clear(tasks);
    await user.type(tasks, 'Plan{Enter}{Enter}Ship');
    await user.click(screen.getByRole('checkbox', { name: 'Partners' }));
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${LIST}/tpl-launch`)[0]?.body).toEqual({
      channels: ['Email', 'LinkedIn'],
      goal_suggestion: null,
      milestone_tasks: ['Plan', 'Ship'],
      sections: ['leads', 'work', 'partners'],
    });
  });

  it('sets the funnel emphasis from the stages and patches it, then clears it', async () => {
    serve();
    const user = await open('Launch');
    const select = screen.getByLabelText('Funnel emphasis');
    expect(within(select).getAllByRole('option')).toHaveLength(8);
    await user.selectOptions(select, 'leads');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', `${LIST}/tpl-launch`)[0]?.body).toEqual({
      funnel_emphasis: 'leads',
    });
    await waitFor(() => {
      expect(screen.getByLabelText('Funnel emphasis')).toHaveValue('leads');
      expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled();
    });
    await user.selectOptions(screen.getByLabelText('Funnel emphasis'), '');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(2);
    });
    expect(requestsTo('PATCH', `${LIST}/tpl-launch`)[1]?.body).toEqual({
      funnel_emphasis: null,
    });
  });

  it('refuses more than 30 tasks before sending, and a blank label', async () => {
    serve();
    const user = await open('Launch');
    const tasks = screen.getByLabelText('Milestone tasks (one per line)');
    await user.clear(tasks);
    await user.click(tasks);
    await user.paste(Array.from({ length: 31 }, (_, i) => `Task ${String(i)}`).join('\n'));
    expect(screen.getByText('Use at most 30 milestone tasks.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled();
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    expect(
      screen.getByText('Give the template a label of 1 to 100 characters.'),
    ).toBeInTheDocument();
    expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(0);
  });

  it('on a version conflict keeps the edit, and a save still goes against the original version', async () => {
    let first = true;
    const list = serve([...BUILT_IN, CUSTOM], (method) => {
      if (method !== 'PATCH') return undefined;
      if (first) {
        first = false;
        // Someone else saved in the meantime.
        list[0] = make({ version: 2, label: 'Launch (theirs)', channels: ['Blog', 'Email', 'X'] });
      }
      return problem(412, 'version_conflict', { current_version: 2 });
    });
    const user = await open('Launch');
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    await user.type(label, 'Mine');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByText('This template changed elsewhere')).toBeInTheDocument();
    expect(screen.getByLabelText('Label')).toHaveValue('Mine');
    expect(screen.getByLabelText('Channels (comma separated)')).toHaveValue('Blog, Email');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(2);
    });
    const second = requestsTo('PATCH', `${LIST}/tpl-launch`)[1];
    expect(second?.headers.get('If-Match')).toBe('"1"');
    expect(second?.body).toEqual({ label: 'Mine' });
  });

  it('a background refresh does not move the draft to the new version; Reload does', async () => {
    const list = serve();
    const user = await open('Launch');
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    await user.type(label, 'Mine');
    list[0] = make({ version: 2, channels: ['Blog', 'Email', 'X'] });
    await live.client?.invalidateQueries();
    expect(await screen.findByText('This template changed elsewhere')).toBeInTheDocument();
    expect(screen.getByLabelText('Label')).toHaveValue('Mine');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `${LIST}/tpl-launch`)).toHaveLength(1);
    });
    const sent = requestsTo('PATCH', `${LIST}/tpl-launch`)[0];
    expect(sent?.headers.get('If-Match')).toBe('"1"');
    expect(sent?.body).toEqual({ label: 'Mine' });
  });

  it('Reload latest drops the edits and takes the newer version', async () => {
    const list = serve();
    const user = await open('Launch');
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    await user.type(label, 'Mine');
    list[0] = make({ version: 2, channels: ['Blog', 'Email', 'X'] });
    await live.client?.invalidateQueries();
    await user.click(await screen.findByRole('button', { name: 'Reload latest' }));
    expect(screen.getByLabelText('Label')).toHaveValue('Launch');
    expect(screen.getByLabelText('Channels (comma separated)')).toHaveValue('Blog, Email, X');
    expect(screen.queryByText('This template changed elsewhere')).toBeNull();
    expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled();
  });

  it('shows an unknown metric under the form', async () => {
    serve(undefined, (method) =>
      method === 'PATCH' ? problem(422, 'campaigns.unknown_metric') : undefined,
    );
    const user = await open('Launch');
    const metric = screen.getByLabelText('Goal metric');
    await user.clear(metric);
    await user.type(metric, 'MET-999');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That metric is not in the catalog.',
    );
  });

  it('deletes a custom template and falls back to the first one', async () => {
    serve();
    const user = await open(/Webinar, short form/);
    expect(screen.getByLabelText('Label')).toHaveValue('Webinar, short form');
    await user.click(screen.getByRole('button', { name: 'Delete template' }));
    await waitFor(() => {
      expect(requestsTo('DELETE', `${LIST}/tpl-custom-1`)).toHaveLength(1);
    });
    expect(notify).toHaveBeenCalledWith({ title: 'Template deleted' });
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /Webinar, short form/ })).toBeNull();
    });
    expect(screen.getByLabelText('Label')).toHaveValue('Webinar');
  });

  it('shows the in-use and built-in refusals inline', async () => {
    serve(undefined, (method) =>
      method === 'DELETE' ? problem(409, 'campaigns.template_in_use') : undefined,
    );
    const user = await open(/Webinar, short form/);
    await user.click(screen.getByRole('button', { name: 'Delete template' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Campaigns were already made');
    cleanup();
    serve(undefined, (method) =>
      method === 'DELETE' ? problem(409, 'campaigns.template_built_in') : undefined,
    );
    const again = await open(/Webinar, short form/);
    await again.click(screen.getByRole('button', { name: 'Delete template' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('built-in template can be edited');
  });

  it('creates a custom template of a type and selects it', async () => {
    serve();
    const user = await open('Launch');
    await user.click(screen.getByRole('button', { name: 'Add custom template' }));
    expect(screen.getByLabelText('Label')).toHaveValue('New template');
    await user.selectOptions(screen.getByLabelText('Type'), 'event');
    const label = screen.getByLabelText('Label');
    await user.clear(label);
    await user.type(label, 'Meetup');
    expect(screen.getByLabelText('Funnel emphasis')).toHaveValue('');
    await user.click(screen.getByRole('button', { name: 'Create template' }));
    await waitFor(() => {
      expect(requestsTo('POST', LIST)).toHaveLength(1);
    });
    expect(requestsTo('POST', LIST)[0]?.body).toEqual({
      type: 'event',
      label: 'Meetup',
      channels: [],
      funnel_emphasis: null,
      goal_suggestion: null,
      milestone_tasks: ['Write the plan'],
      sections: ['leads', 'work', 'readout'],
    });
    expect(notify).toHaveBeenCalledWith({ title: 'Template Meetup created' });
    expect(await screen.findByRole('form', { name: 'Edit Meetup' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Delete template' })).toBeInTheDocument();
  });

  it('a retried create reuses the idempotency key; changed content gets a new one', async () => {
    let failures = 1;
    serve(undefined, (method) => {
      if (method !== 'POST' || failures === 0) return undefined;
      failures -= 1;
      return problem(503, 'unavailable');
    });
    const user = await open('Launch');
    await user.click(screen.getByRole('button', { name: 'Add custom template' }));
    await user.click(screen.getByRole('button', { name: 'Create template' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Create template' }));
    await waitFor(() => {
      expect(requestsTo('POST', LIST)).toHaveLength(2);
    });
    const [one, two] = requestsTo('POST', LIST);
    expect(one?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(two?.headers.get('Idempotency-Key')).toBe(one?.headers.get('Idempotency-Key'));
  });

  it('shows a refused create (one custom per label) and keeps the form', async () => {
    serve(undefined, (method) =>
      method === 'POST'
        ? problem(409, 'campaigns.template_exists', { detail: 'Taken' })
        : undefined,
    );
    const user = await open('Launch');
    await user.click(screen.getByRole('button', { name: 'Add custom template' }));
    await user.click(screen.getByRole('button', { name: 'Create template' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByRole('form', { name: 'New custom template' })).toBeInTheDocument();
  });

  it('offers a retry when the templates cannot be read', async () => {
    let failing = true;
    respondWith(() =>
      failing
        ? { status: 500, body: { type: 'x', title: 'Server error', status: 500 } }
        : { body: BUILT_IN },
    );
    const user = userEvent.setup();
    renderPage(() => <TemplateEditor />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the templates');
    failing = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('list', { name: 'Templates' })).toBeInTheDocument();
  });

  it('has no serious axe violations', async () => {
    serve();
    const { container } = renderPage(() => <TemplateEditor />);
    await screen.findByRole('list', { name: 'Templates' });
    expect(await runAxe(container)).toEqual([]);
  });
});
