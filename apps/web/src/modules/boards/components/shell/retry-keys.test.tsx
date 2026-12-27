import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BoardVersion } from '../../versions/types';
import type { BoardRecord } from '../../types';

const saveVersion = vi.fn<(ref: string, label: string, key?: string) => Promise<unknown>>();
const restoreVersion = vi.fn<(ref: string, id: string, key?: string) => Promise<unknown>>();
const saveAsTemplate = vi.fn<(ref: string, body: unknown, key?: string) => Promise<unknown>>();

vi.mock('@/shell/sdk', () => ({
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  invalidateQueries: () => Promise.resolve(),
  notify: vi.fn(),
}));
vi.mock('../../versions/api', () => ({
  saveVersion: (ref: string, label: string, key?: string) => saveVersion(ref, label, key),
  restoreVersion: (ref: string, id: string, key?: string) => restoreVersion(ref, id, key),
}));
vi.mock('../../requests', () => ({
  templatesQuery: () => ({
    queryKey: ['boards', 'aux', 'templates'],
    queryFn: () => Promise.resolve({ items: [] }),
  }),
  saveAsTemplate: (ref: string, body: unknown, key?: string) => saveAsTemplate(ref, body, key),
}));

const { RestoreDialog } = await import('./RestoreDialog');
const { SaveVersionDialog } = await import('./SaveVersionDialog');
const { SaveAsTemplateDialog } = await import('./SaveAsTemplateDialog');

const lostResponse = new Error('network down');

beforeEach(() => {
  saveVersion.mockReset();
  restoreVersion.mockReset();
  saveAsTemplate.mockReset();
});

/** The app retries a mutation that failed on the network; this client does it at once. */
function renderRetrying(ui: ReactElement) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: 1, retryDelay: 0 } },
  });
  return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
}

describe('idempotency keys survive automatic retries', () => {
  it('save version sends the same key again when the first response is lost', async () => {
    saveVersion.mockRejectedValueOnce(lostResponse).mockResolvedValue({ id: 'v1' });
    renderRetrying(<SaveVersionDialog boardKey="B-1" onClose={vi.fn()} />);
    await userEvent.type(screen.getByRole('textbox', { name: 'Name' }), 'Before launch');
    await userEvent.click(screen.getByRole('button', { name: 'Save version' }));
    await waitFor(() => {
      expect(saveVersion).toHaveBeenCalledTimes(2);
    });
    expect(saveVersion.mock.calls[0]?.[2]).toBeTruthy();
    expect(saveVersion.mock.calls[1]?.[2]).toBe(saveVersion.mock.calls[0]?.[2]);
  });

  it('save as template sends the same key again when the first response is lost', async () => {
    saveAsTemplate
      .mockRejectedValueOnce(lostResponse)
      .mockResolvedValue({ key: 'B-9', title: 'T' });
    const board = { key: 'B-3', title: 'Retro', description: '' } as unknown as BoardRecord;
    renderRetrying(<SaveAsTemplateDialog board={board} onClose={vi.fn()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Save template' }));
    await waitFor(() => {
      expect(saveAsTemplate).toHaveBeenCalledTimes(2);
    });
    expect(saveAsTemplate.mock.calls[0]?.[2]).toBeTruthy();
    expect(saveAsTemplate.mock.calls[1]?.[2]).toBe(saveAsTemplate.mock.calls[0]?.[2]);
  });

  it('restore reuses the safety-version key and the restore key, one pair per submission', async () => {
    saveVersion.mockResolvedValue({ id: 'safety' });
    restoreVersion.mockRejectedValueOnce(lostResponse).mockResolvedValue({ restored: 1 });
    const version = { id: 'v-1', kind: 'manual', label: 'Launch' } as unknown as BoardVersion;
    renderRetrying(<RestoreDialog boardKey="B-1" version={version} onClose={vi.fn()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Restore' }));
    await waitFor(() => {
      expect(restoreVersion).toHaveBeenCalledTimes(2);
    });
    expect(saveVersion).toHaveBeenCalledTimes(2);
    const safety = saveVersion.mock.calls.map((call) => call[2]);
    const restore = restoreVersion.mock.calls.map((call) => call[2]);
    expect(safety[0]).toBeTruthy();
    expect(safety[1]).toBe(safety[0]);
    expect(restore[1]).toBe(restore[0]);
    expect(restore[0]).not.toBe(safety[0]);
  });
});
