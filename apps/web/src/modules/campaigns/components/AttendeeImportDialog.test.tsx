import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AttendeeImport } from '../types';
import { BASE } from './lead-test-kit';
import { problem } from './page-test-kit';
import { installServer, makeCampaign, renderWithQuery, requestsTo, respondWith } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});

const hold = vi.hoisted(() => ({ gate: undefined as Promise<void> | undefined }));
/** Holds the next dry run until `hold.gate` settles, so a test can change inputs meanwhile. */
vi.mock('../api', async (importOriginal) => {
  const real = await importOriginal<typeof import('../api')>();
  return {
    ...real,
    importAttendees: async (...args: Parameters<typeof real.importAttendees>) => {
      const gate = hold.gate;
      if (args[1].dry_run && gate) {
        hold.gate = undefined;
        await gate;
      }
      return real.importAttendees(...args);
    },
  };
});

const { AttendeeImportDialog } = await import('./AttendeeImportDialog');

installServer();
afterEach(cleanup);

const campaign = makeCampaign('MC-1', { type: 'webinar' });
const URL_PATH = `${BASE}/attendees:import`;
const CSV = 'email,name\ndana@attendees.example,Dana Whitfield\n';

const result = (over: Partial<AttendeeImport> = {}): AttendeeImport => ({
  dry_run: true,
  rows: 5,
  linked: [{ row: 1, person_key: 'P-801', name: 'Dana Whitfield' }],
  already_linked: [{ row: 2, person_key: 'P-802', name: 'Sam Ito' }],
  suggested: [{ row: 3, email: 'nia@attendees.example', name: 'Nia Newcomer' }],
  invalid: [
    { row: 4, reason: 'bad_email' },
    { row: 5, reason: 'duplicate_in_file' },
  ],
  retracted: [],
  erased: 0,
  ...over,
});

/** The import answers: a dry run gets the preview, a real run the confirmed result. */
const serve = (over: { preview?: () => { status?: number; body?: unknown } } = {}) => {
  respondWith((request) => {
    if (request.method === 'POST' && request.path === URL_PATH) {
      const body = request.body as { dry_run: boolean };
      if (body.dry_run) return over.preview ? over.preview() : { body: result() };
      return { body: result({ dry_run: false }) };
    }
    return { status: 404, body: {} };
  });
};

function mount() {
  const onOpenChange = vi.fn();
  renderWithQuery(<AttendeeImportDialog campaign={campaign} open onOpenChange={onOpenChange} />);
  return onOpenChange;
}

const csvFile = (name = 'guests.csv', text = CSV, type = 'text/csv') =>
  new File([text], name, { type });

async function chooseAndLabel(user: ReturnType<typeof userEvent.setup>, label = 'Oct webinar') {
  await user.upload(screen.getByLabelText('CSV file'), csvFile());
  await screen.findByText('guests.csv');
  await user.type(screen.getByRole('textbox', { name: /Source label/ }), label);
}

describe('AttendeeImportDialog', () => {
  it('keeps Preview off until a file and a label are in, and shows the file name', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    const preview = screen.getByRole<HTMLButtonElement>('button', { name: 'Preview' });
    expect(preview.disabled).toBe(true);
    await user.upload(screen.getByLabelText('CSV file'), csvFile());
    expect(await screen.findByText('guests.csv')).toBeTruthy();
    expect(preview.disabled).toBe(true);
    await user.type(screen.getByRole('textbox', { name: /Source label/ }), 'Oct webinar');
    expect(preview.disabled).toBe(false);
  });

  it('refuses a file that is not a CSV, inline, and sends nothing', async () => {
    serve();
    mount();
    const user = userEvent.setup({ applyAccept: false });
    await user.upload(screen.getByLabelText('CSV file'), csvFile('guests.xlsx', 'x', 'text/plain'));
    expect((await screen.findByRole('alert')).textContent).toBe('Choose a CSV file (.csv).');
    expect(requestsTo('POST', URL_PATH)).toHaveLength(0);
  });

  it('refuses an empty file', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await user.upload(screen.getByLabelText('CSV file'), csvFile('guests.csv', ''));
    expect((await screen.findByRole('alert')).textContent).toBe('The file is empty.');
  });

  it('previews with dry_run true and lists the four groups by name, never by id', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.type(
      screen.getByRole('textbox', { name: /Link/ }),
      'https://events.acme.example/list',
    );
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    const linked = await screen.findByRole('table', { name: 'Will be linked' });
    expect(within(linked).getByText('Dana Whitfield')).toBeTruthy();
    expect(within(linked).getByText('P-801')).toBeTruthy();
    expect(
      within(screen.getByRole('table', { name: 'Already linked' })).getByText('Sam Ito'),
    ).toBeTruthy();
    const suggested = screen.getByRole('table', { name: 'Suggested' });
    expect(within(suggested).getByText('Nia Newcomer')).toBeTruthy();
    expect(within(suggested).getByText('nia@attendees.example')).toBeTruthy();
    expect(screen.getByText(/Nobody is created or linked from these/)).toBeTruthy();
    const invalid = screen.getByRole('table', { name: 'Invalid' });
    expect(within(invalid).getByText('Not an email address')).toBeTruthy();
    expect(within(invalid).getByText('The same email appears earlier in the file')).toBeTruthy();
    expect(within(invalid).getByText('Row 4')).toBeTruthy();
    expect(requestsTo('POST', URL_PATH)[0]?.body).toEqual({
      csv: CSV,
      source_label: 'Oct webinar',
      url: 'https://events.acme.example/list',
      dry_run: true,
    });
    expect(screen.getByRole('button', { name: 'Link 1 person' })).toBeTruthy();
  });

  it('confirms with dry_run false, shows the counts and closes on Close', async () => {
    serve();
    const onOpenChange = mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await user.click(await screen.findByRole('button', { name: 'Link 1 person' }));
    expect(await screen.findByText('Import finished')).toBeTruthy();
    expect(screen.getByText('1 (not created)')).toBeTruthy();
    const posts = requestsTo('POST', URL_PATH);
    expect(posts).toHaveLength(2);
    expect(posts[1]?.body).toMatchObject({
      dry_run: false,
      url: null,
      source_label: 'Oct webinar',
    });
    // The dialog's own corner X is also named Close; either one asks to close.
    for (const button of screen.getAllByRole('button', { name: 'Close' })) {
      await user.click(button);
    }
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('drops the preview when the label changes, so the confirm button needs a new preview', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await screen.findByRole('table', { name: 'Will be linked' });
    await user.type(screen.getByRole('textbox', { name: /Source label/ }), ' 2');
    expect(screen.queryByRole('table', { name: 'Will be linked' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Link \d+ / })).toBeNull();
  });

  it('offers no confirm when nobody would be linked', async () => {
    respondWith(() => ({ body: result({ linked: [] }) }));
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await screen.findByRole('table', { name: 'Suggested' });
    expect(screen.queryByRole('button', { name: /^Link \d+ / })).toBeNull();
  });

  it('shows a 403 as the read-only words, inline', async () => {
    serve({ preview: () => problem(403, 'forbidden') });
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await waitFor(() => {
      expect(screen.getByRole('alert').textContent).toBe(
        'You can view this campaign but not change it.',
      );
    });
  });

  it('shows a 422 message inline and keeps the file', async () => {
    serve({ preview: () => problem(422, 'invalid_input') });
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    expect(await screen.findByRole('alert')).toBeTruthy();
    expect(screen.getByText('guests.csv')).toBeTruthy();
  });

  it('ignores a preview that arrives after the label changed, so nothing stale can be confirmed', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    let release: () => void = () => undefined;
    hold.gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await user.type(screen.getByRole('textbox', { name: /Source label/ }), ' 2');
    release();
    await waitFor(() => {
      expect(requestsTo('POST', URL_PATH)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Preview' }).disabled).toBe(
        false,
      );
    });
    expect(screen.queryByRole('table', { name: 'Will be linked' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Link \d+ / })).toBeNull();
  });

  it('ignores a preview that arrives after another file was chosen', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    let release: () => void = () => undefined;
    hold.gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await user.upload(
      screen.getByLabelText('CSV file'),
      csvFile('other.csv', 'email,name\nsam@attendees.example,Sam Ito\n'),
    );
    await screen.findByText('other.csv');
    release();
    await waitFor(() => {
      expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Preview' }).disabled).toBe(
        false,
      );
    });
    expect(screen.queryByRole('table', { name: 'Will be linked' })).toBeNull();
  });

  it('confirms exactly the data that was previewed', async () => {
    serve();
    mount();
    const user = userEvent.setup();
    await chooseAndLabel(user);
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    await user.click(await screen.findByRole('button', { name: 'Link 1 person' }));
    await screen.findByText('Import finished');
    const [dry, real] = requestsTo('POST', URL_PATH);
    expect(real?.body).toEqual({ ...(dry?.body as object), dry_run: false });
  });
});
