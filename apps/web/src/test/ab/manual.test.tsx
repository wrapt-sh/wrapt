import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { armMoments, manualSnapshot } from '@/mocks/ab-writes';
import { open, setupAbWorld } from './harness';

setupAbWorld();

const pane = async (key: string) => {
  await open(`/ab/${key}`);
  const el = await waitFor(() => {
    const found = document.querySelector<HTMLElement>(`[data-ab-detail="${key}"]`);
    if (!found) throw new Error('the detail pane is not there yet');
    return found;
  });
  return within(el);
};

const dialog = async () => within(await screen.findByRole('dialog', { name: 'Enter results' }));
const puts = () =>
  mockAb.writes.filter((w) => w.method === 'PATCH' && w.path.endsWith('/manual-results'));

describe('Enter results by hand (DT10b B4b, ABT-FR-23)', { timeout: 20_000 }, () => {
  it('is offered on a stopped test and on a manual-mode one, and nowhere else', async () => {
    const stopped = await pane('AB-10');
    expect(await stopped.findByRole('button', { name: 'Enter results' })).toBeVisible();
  });

  it('is not offered on a running test with computed results', async () => {
    const running = await pane('AB-14');
    await running.findByRole('button', { name: 'Stop…' });
    expect(running.queryByRole('button', { name: 'Enter results' })).toBeNull();
  });

  it('is offered on a running test in manual mode', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-13');
    if (!f) throw new Error('no AB-13');
    f.experiment.results_mode = 'manual';
    const p = await pane('AB-13');
    expect(await p.findByRole('button', { name: 'Enter results' })).toBeVisible();
  });

  it('checks every arm: units are required and conversions cannot exceed them', async () => {
    const user = userEvent.setup();
    const p = await pane('AB-10');
    await user.click(await p.findByRole('button', { name: 'Enter results' }));
    const d = await dialog();
    await user.click(d.getByRole('button', { name: 'Save results' }));
    expect(await d.findByRole('alert')).toHaveTextContent('Arm A: enter the units.');
    await user.type(d.getByLabelText('Units in arm A'), '1000');
    await user.type(d.getByLabelText('Conversions in arm A'), '50');
    await user.type(d.getByLabelText('Units in arm B'), '1000');
    await user.type(d.getByLabelText('Conversions in arm B'), '1200');
    await user.click(d.getByRole('button', { name: 'Save results' }));
    expect(await d.findByRole('alert')).toHaveTextContent(
      'Arm B: conversions cannot be more than the units.',
    );
    expect(puts()).toHaveLength(0);
  });

  it('checks the sum and the sum of squares of a mean metric', async () => {
    const user = userEvent.setup();
    const p = await pane('AB-10');
    await user.click(await p.findByRole('button', { name: 'Enter results' }));
    const d = await dialog();
    await user.selectOptions(d.getByLabelText('Entry for Banner click-through'), 'sums');
    await user.type(d.getByLabelText('Units in arm A'), '100');
    await user.type(d.getByLabelText('Sum in arm A'), '500');
    await user.type(d.getByLabelText('Sum of squares in arm A'), '10');
    await user.click(d.getByRole('button', { name: 'Save results' }));
    expect(await d.findByRole('alert')).toHaveTextContent(
      'Arm A: the sum of squares is too small for that sum.',
    );
    expect(puts()).toHaveLength(0);
  });

  it('saves the table, shows the computed lift and interval, and the results read Manual', async () => {
    const user = userEvent.setup();
    const p = await pane('AB-10');
    await user.click(await p.findByRole('button', { name: 'Enter results' }));
    const d = await dialog();
    await user.type(d.getByLabelText('Units in arm A'), '2000');
    await user.type(d.getByLabelText('Conversions in arm A'), '100');
    await user.type(d.getByLabelText('Units in arm B'), '2000');
    await user.type(d.getByLabelText('Conversions in arm B'), '130');
    await user.click(d.getByRole('button', { name: 'Save results' }));

    const saved = await d.findByRole('status');
    expect(saved).toHaveTextContent(/Lift, B vs A: \+30\.0%/);
    expect(saved).toHaveTextContent(/95% interval/);
    expect(puts()[0]?.body).toEqual({
      metrics: [
        {
          metric: 'Banner click-through',
          role: 'primary',
          arms: [
            { variant_key: 'A', units: 2000, conversions: 100 },
            { variant_key: 'B', units: 2000, conversions: 130 },
          ],
        },
      ],
    });

    await user.click(d.getByText('Close'));
    const result = within(await p.findByRole('group', { name: 'Result' }));
    expect(result.getByText('Manual')).toBeVisible();
  });
});

describe(
  'The mock computes like the server (support for the tests above)',
  { timeout: 20_000 },
  () => {
    it('derives mean and variance from conversions and from sums', () => {
      expect(armMoments({ variant_key: 'A', units: 100, conversions: 25 })).toEqual({
        mean: 0.25,
        variance: 0.1875,
      });
      expect(armMoments({ variant_key: 'A', units: 4, sum: 8, sum_sq: 20 })).toEqual({
        mean: 2,
        variance: 1,
      });
      expect(armMoments({ variant_key: 'A', units: 10, conversions: 11 })).toBeUndefined();
      expect(armMoments({ variant_key: 'A', units: 0, conversions: 0 })).toBeUndefined();
    });

    it('gives the lift of the second arm against the first', () => {
      const s = manualSnapshot(
        [
          {
            metric: 'Clicks',
            role: 'primary',
            arms: [
              { variant_key: 'A', units: 2000, conversions: 100 },
              { variant_key: 'B', units: 2000, conversions: 130 },
            ],
          },
        ],
        1,
      );
      expect(s.kind).toBe('manual');
      expect(s.stats.primary?.lift).toBeCloseTo(0.3, 5);
      expect(s.stats.primary?.ci_low).toBeLessThan(0.3);
    });
  },
);
