import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { open, setupLoopsWorld } from './harness';

setupLoopsWorld();

const drawer = () => screen.findByRole('dialog');
const record = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};

describe('/r/ routing (AG7b F1)', () => {
  it('opens a loop ref on its page', async () => {
    const { router } = await open('/r/L-3');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-3');
    });
  });

  it('opens a run ref on the run page', async () => {
    const run = record('L-3').runs[0];
    if (!run) throw new Error('fixture L-3 has no run');
    const { router } = await open(`/r/L-3/run-${String(run.number)}`);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/loops/L-3/runs/${String(run.number)}`);
    });
  });
});

describe('the loop peek (AG7b F1)', () => {
  it('shows the header, the stats, the last five runs and a link to the loop', async () => {
    await open('/loops/L-1?peek=L-3');
    const peek = await drawer();
    const body = await within(peek).findByRole('group', { name: 'Loop summary' });
    expect(await within(body).findByText(record('L-3').name)).toBeInTheDocument();
    expect(within(body).getByText(/Active|Paused|Draft/)).toBeInTheDocument();
    expect(await within(body).findByText('Tom Becker')).toBeInTheDocument();
    expect(within(body).getByText('Runs, last 7 days')).toBeInTheDocument();
    expect(within(body).getByText('Succeeded')).toBeInTheDocument();
    const runs = await within(body).findByRole('list', { name: 'Last runs' });
    const rows = within(runs).getAllByRole('listitem');
    expect(rows.length).toBeGreaterThan(0);
    expect(rows.length).toBeLessThanOrEqual(5);
    expect(body.textContent).not.toMatch(/0192f3a0/);
    const open_ = within(peek).getByRole('link', { name: 'Open loop' });
    expect(open_).toHaveAttribute('href', '/loops/L-3');
  });

  it('says a loop without runs has none yet', async () => {
    const draft = [...mockLoops.loops.values()].find((l) => l.status === 'draft');
    if (!draft) throw new Error('fixture has no draft');
    await open(`/loops/L-1?peek=${draft.key}`);
    const body = await within(await drawer()).findByRole('group', { name: 'Loop summary' });
    expect(await within(body).findByText(/No runs yet/)).toBeInTheDocument();
  });

  it('reads like a message when the loop is gone', async () => {
    await open('/loops/L-1?peek=L-999');
    const peek = await drawer();
    await waitFor(() => {
      expect(peek.textContent).toMatch(/not found|unavailable|could not/i);
    });
  });
});

describe('the run peek (AG7b F1)', () => {
  it('shows "Run of <name>", the status, the summary and a link to the run', async () => {
    const loop = record('L-3');
    const run = loop.runs[0];
    if (!run) throw new Error('fixture L-3 has no run');
    const ref = `L-3/run-${String(run.number)}`;
    await open(`/loops/L-1?peek=${ref}`);
    const peek = await drawer();
    const body = await within(peek).findByRole('group', { name: 'Run summary' });
    expect(await within(body).findByText(`Run of ${loop.name}`)).toBeInTheDocument();
    expect(within(body).getByText(/Took|Queued|Running/)).toBeInTheDocument();
    expect(within(peek).getByRole('link', { name: 'Open run' })).toHaveAttribute(
      'href',
      `/loops/L-3/runs/${String(run.number)}`,
    );
  });
});
