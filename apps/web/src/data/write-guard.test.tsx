import { ApiError } from '@wrapt/api-client/query';
import { onlineManager } from '@tanstack/react-query';
import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createMaintenanceStore } from '@/shell/system/maintenance-store';
import { getWriteState, guardedMutationFn, useWriteState } from './write-guard';

afterEach(() => {
  onlineManager.setOnline(true);
});

describe('guardedMutationFn', () => {
  it('calls through when online and not in maintenance', async () => {
    const fn = vi.fn((n: number) => Promise.resolve(n * 2));
    const maintenance = createMaintenanceStore();
    await expect(guardedMutationFn(fn, { maintenance })(21)).resolves.toBe(42);
    expect(fn).toHaveBeenCalledWith(21);
  });

  it('throws an offline ApiError without calling fn', async () => {
    const fn = vi.fn(() => Promise.resolve('sent'));
    onlineManager.setOnline(false);
    const result = guardedMutationFn(fn, { maintenance: createMaintenanceStore() })(undefined);
    await expect(result).rejects.toMatchObject({ kind: 'offline' });
    await expect(result).rejects.toBeInstanceOf(ApiError);
    expect(fn).not.toHaveBeenCalled();
  });

  it('throws a maintenance ApiError carrying the message without calling fn', async () => {
    const fn = vi.fn(() => Promise.resolve('sent'));
    const maintenance = createMaintenanceStore();
    maintenance.getState().setMaintenance({ read_only: true, message: 'Database upgrade' });
    const result = guardedMutationFn(fn, { maintenance })(undefined);
    await expect(result).rejects.toMatchObject({ kind: 'maintenance' });
    await expect(result).rejects.toThrow('Database upgrade');
    expect(fn).not.toHaveBeenCalled();
  });

  it('checks again on every call, so a retry after going offline is refused', async () => {
    const fn = vi.fn(() => Promise.resolve('sent'));
    const guarded = guardedMutationFn(fn, { maintenance: createMaintenanceStore() });
    await guarded(undefined);
    onlineManager.setOnline(false);
    await expect(guarded(undefined)).rejects.toMatchObject({ kind: 'offline' });
    expect(fn).toHaveBeenCalledOnce();
  });
});

describe('useWriteState', () => {
  it('is enabled by default', () => {
    const maintenance = createMaintenanceStore();
    const { result } = renderHook(() => useWriteState({ maintenance }));
    expect(result.current).toEqual({ disabled: false, reason: null, label: null });
  });

  it('follows the browser online state', () => {
    const maintenance = createMaintenanceStore();
    const { result } = renderHook(() => useWriteState({ maintenance }));
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(result.current).toEqual({ disabled: true, reason: 'offline', label: 'Offline' });
    act(() => {
      onlineManager.setOnline(true);
    });
    expect(result.current.disabled).toBe(false);
  });

  it('follows read-only maintenance', () => {
    const maintenance = createMaintenanceStore();
    const { result } = renderHook(() => useWriteState({ maintenance }));
    act(() => {
      maintenance.getState().setMaintenance({ read_only: true });
    });
    expect(result.current).toEqual({
      disabled: true,
      reason: 'maintenance',
      label: 'Read-only maintenance',
    });
    act(() => {
      maintenance.getState().setMaintenance({ read_only: false });
    });
    expect(result.current.disabled).toBe(false);
  });

  it('reports offline first when both apply', () => {
    const maintenance = createMaintenanceStore();
    maintenance.getState().setMaintenance({ read_only: true });
    onlineManager.setOnline(false);
    const { result } = renderHook(() => useWriteState({ maintenance }));
    expect(result.current.reason).toBe('offline');
  });
});

describe('settings maintenance exemption', () => {
  it('exempts maintenance in the callback, reactive state and callback state; still blocks offline', async () => {
    const maintenance = createMaintenanceStore();
    maintenance.getState().setMaintenance({ read_only: true });
    const options = { maintenance, maintenanceExempt: true };
    const fn = vi.fn(() => Promise.resolve('saved'));
    const guarded = guardedMutationFn(fn, options);
    const { result } = renderHook(() => useWriteState(options));
    expect(result.current.disabled).toBe(false);
    expect(getWriteState(options).disabled).toBe(false);
    await expect(guarded(undefined)).resolves.toBe('saved');
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(result.current.reason).toBe('offline');
    expect(getWriteState(options).reason).toBe('offline');
    await expect(guarded(undefined)).rejects.toMatchObject({ kind: 'offline' });
    expect(fn).toHaveBeenCalledOnce();
  });
});
