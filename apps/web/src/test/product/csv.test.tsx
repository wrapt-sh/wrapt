import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { open, setupProductWorld } from './harness';

const downloads = vi.hoisted(() => ({ files: [] as { blob: Blob; name: string }[] }));
vi.mock('@/shell/download', () => ({
  downloadBlob: (blob: Blob, name: string) => {
    downloads.files.push({ blob, name });
  },
}));

setupProductWorld();

afterEach(() => {
  downloads.files.length = 0;
});

/** Clicks the "Export CSV" of the named panel and returns the file name and its lines. */
async function exportOf(panel: string): Promise<{ name: string; lines: string[] }> {
  const user = userEvent.setup();
  const region = within(await screen.findByRole('region', { name: panel }));
  const button = await region.findByRole('button', { name: 'Export CSV' });
  await vi.waitFor(() => {
    expect(button).toBeEnabled();
  });
  await user.click(button);
  const file = downloads.files.at(-1);
  if (!file) throw new Error('nothing was downloaded');
  expect(file.blob.type).toBe('text/csv;charset=utf-8');
  return { name: file.name, lines: (await file.blob.text()).split('\r\n') };
}

describe('CSV export of every Product table (DT6b I5b, PRD-07 §2.3)', () => {
  it('exports the funnel Steps table with raw counts and ratios', async () => {
    await open('/product/funnels');
    const { name, lines } = await exportOf('Steps');
    expect(name).toMatch(/^funnel-.*\.csv$/);
    expect(lines[0]).toBe('Step,Workspaces,From previous,From first step');
    expect(lines[1]).toBe('Account created,1240,,1');
    expect(lines[2]?.split(',').slice(0, 2)).toEqual(['Repo connected', '868']);
    expect(Number(lines[2]?.split(',')[2])).toBeCloseTo(0.7, 2);
  });

  it('exports the retention cohorts', async () => {
    await open('/product/retention');
    const { name, lines } = await exportOf('Weekly retention by signup cohort');
    expect(name).toMatch(/^retention-.*\.csv$/);
    expect(lines[0]?.split(',').slice(0, 3)).toEqual(['Cohort', 'Size', 'W0']);
    expect(lines[1]?.split(',').slice(0, 2)).toHaveLength(2);
    expect(lines[1]).toMatch(/^\d{4}-\d{2}-\d{2},\d+,1(,|$)/);
  });

  it('exports the catalog and the changes', async () => {
    await open('/product/catalog');
    const catalog = await exportOf('Catalog');
    expect(catalog.name).toBe('catalog.csv');
    expect(catalog.lines[0]).toBe('Metric,Key,Status,Version,Certified version,Source,Tags');
    expect(
      catalog.lines.some((l) => l.startsWith('Weekly active workspaces,MET-1,certified')),
    ).toBe(true);
  });

  it('exports the changes table', async () => {
    await open('/product/changes');
    await screen.findByRole('table');
    const changes = await exportOf('Changes');
    expect(changes.name).toBe('changes.csv');
    expect(changes.lines[0]).toBe('Date,Kind,Change,Ref,Namespace,Source');
    expect(changes.lines.length).toBeGreaterThan(2);
  });

  it('exports the versions of a metric', async () => {
    await open('/product/metrics/MET-2');
    const versions = await exportOf('Versions');
    expect(versions.name).toBe('metric-MET-2-versions.csv');
    expect(versions.lines[0]).toBe('Version,Created,State');
    expect(versions.lines[1]).toMatch(/^\d+,\d{4}-/);
  });
});
