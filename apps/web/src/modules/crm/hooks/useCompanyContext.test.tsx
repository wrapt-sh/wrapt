import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ShortcutBinding } from '@/shell/sdk';
import {
  COMPANY_PAGE_SCOPE,
  snapshotCompanyList,
  useAdoptCompanyPeekContext,
  useCompanyContext,
} from './useCompanyContext';

const navigate = vi.hoisted(() => vi.fn());
const bindings = vi.hoisted(() => new Map<string, unknown>());
const routerState = vi.hoisted(() => ({ ctx: undefined as string | undefined }));
vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  useNavigate: () => navigate,
  useRouterState: ({ select }: { select: (s: unknown) => unknown }) =>
    select({ location: { search: { ctx: routerState.ctx } } }),
}));
// `vi.importActual` (not an `import()` type) keeps the boundary rule from seeing a module import.
vi.mock('@/shell/keyboard/hooks', async () => ({
  ...(await vi.importActual<Record<string, unknown>>('@/shell/keyboard/hooks')),
  useShortcut: (binding: { id: string }) => {
    bindings.set(binding.id, binding);
  },
}));

beforeEach(() => {
  sessionStorage.clear();
  navigate.mockClear();
  bindings.clear();
  routerState.ctx = undefined;
});

describe('company list context', () => {
  it('snapshots the keys and the page finds itself by either key', () => {
    const ctx = snapshotCompanyList(['C-1', 'C-2', 'C-3'], 'board', 'Pipeline') ?? '';
    const { result } = renderHook(() => useCompanyContext(['D-7', 'C-2'], ctx));
    expect(`${String(result.current.position)} / ${String(result.current.total)}`).toBe('2 / 3');
    expect(result.current.prevKey).toBe('C-1');
    expect(result.current.nextKey).toBe('C-3');
  });

  it('is empty without a ctx, and when neither key is in the list', () => {
    const ctx = snapshotCompanyList(['C-1'], 'list', 'Companies') ?? '';
    const noCtx = renderHook(() => useCompanyContext(['C-1'], undefined));
    expect(noCtx.result.current.position).toBeNull();
    const missing = renderHook(() => useCompanyContext(['C-9', 'D-9'], ctx));
    expect(missing.result.current.position).toBeNull();
  });

  it('steps to the next company with the same ctx, and to a deal page for a deal key', () => {
    const ctx = snapshotCompanyList(['C-1', 'D-4', 'C-3'], 'board', 'Pipeline') ?? '';
    const { result } = renderHook(() => useCompanyContext(['C-1'], ctx));
    act(() => {
      result.current.goNext();
    });
    expect(navigate).toHaveBeenLastCalledWith({
      to: '/crm/deals/$key',
      params: { key: 'D-4' },
      replace: false,
      search: { ctx },
    });
    const second = renderHook(() => useCompanyContext(['D-4'], ctx));
    act(() => {
      second.result.current.goNext();
    });
    expect(navigate).toHaveBeenLastCalledWith({
      to: '/crm/companies/$key',
      params: { key: 'C-3' },
      replace: false,
      search: { ctx },
    });
  });

  it('binds J/K on the company page scope', () => {
    const ctx = snapshotCompanyList(['C-1', 'C-2'], 'board', 'Pipeline') ?? '';
    renderHook(() => useCompanyContext(['C-1'], ctx));
    for (const [id, keys] of [
      ['crm.page-next', 'j'],
      ['crm.page-previous', 'k'],
      ['crm.page-down', 'down'],
      ['crm.page-up', 'up'],
    ] as const) {
      const binding = bindings.get(id) as ShortcutBinding;
      expect(binding.scope).toBe(COMPANY_PAGE_SCOPE);
      expect(binding.keys).toBe(keys);
      expect(binding.when?.()).toBe(true);
    }
  });
});

describe('useAdoptCompanyPeekContext', () => {
  it('puts the list the drawer was opened from into the URL, once', () => {
    const ctx = snapshotCompanyList(['C-1', 'C-2'], 'board', 'Pipeline', 'C-2') ?? '';
    renderHook(() => {
      useAdoptCompanyPeekContext('C-2');
    });
    expect(navigate).toHaveBeenCalledWith({
      to: '/crm/companies/$key',
      params: { key: 'C-2' },
      replace: true,
      search: { ctx },
    });
    navigate.mockClear();
    renderHook(() => {
      useAdoptCompanyPeekContext('C-2');
    });
    expect(navigate).not.toHaveBeenCalled();
  });

  it('does nothing when the URL already has a ctx', () => {
    snapshotCompanyList(['C-1', 'C-2'], 'board', 'Pipeline', 'C-2');
    routerState.ctx = 'already';
    renderHook(() => {
      useAdoptCompanyPeekContext('C-2');
    });
    expect(navigate).not.toHaveBeenCalled();
  });
});
