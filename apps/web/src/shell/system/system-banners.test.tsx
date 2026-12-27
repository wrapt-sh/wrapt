import { onlineManager } from '@tanstack/react-query';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createMaintenanceStore } from './maintenance-store';
import { createMoveStore } from './move-store';
import { SystemBanners } from './SystemBanners';
import { createStatusStore } from './status-store';
import { createVersionStore } from './version-store';

function setup(over: { client?: string } = {}) {
  const status = createStatusStore();
  const version = createVersionStore(over.client ?? 'dev');
  const maintenance = createMaintenanceStore();
  const move = createMoveStore();
  const onReload = vi.fn();
  const view = render(
    <SystemBanners
      status={status}
      version={version}
      maintenance={maintenance}
      move={move}
      onReload={onReload}
    />,
  );
  return { status, version, maintenance, move, onReload, ...view };
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  vi.setSystemTime(new Date('2026-10-23T10:00:00Z'));
});

afterEach(() => {
  onlineManager.setOnline(true);
  vi.useRealTimers();
});

describe('SystemBanners: a move (OV4f)', () => {
  it('shows the read-only moving note while the move holds writes, and clears it after', () => {
    const { move, container } = setup();
    expect(container).toBeEmptyDOMElement();
    act(() => {
      move.getState().setMove({ state: 'moving' });
    });
    expect(screen.getByRole('status')).toHaveTextContent(
      'Wrapt is moving. Changes are paused until the move finishes.',
    );
    act(() => {
      move.getState().setMove({ state: 'normal' });
    });
    expect(container).toBeEmptyDOMElement();
  });

  it('says nothing for a Wrapt that has moved: the app is replaced by the moved page', () => {
    const { move, container } = setup();
    act(() => {
      move.getState().setMove({ state: 'moved', moved_to: 'https://wrapt.northwind.example' });
    });
    expect(container).toBeEmptyDOMElement();
  });
});

describe('SystemBanners', () => {
  it('renders nothing when everything is normal, whatever the environment (no environment banner)', () => {
    const { status, container } = setup();
    expect(container).toBeEmptyDOMElement();
    for (const name of ['production', 'staging', 'development']) {
      act(() => {
        status.getState().setEnvironment({ name, release: '2026.10.26', data_mode: 'sample' });
      });
      expect(container).toBeEmptyDOMElement();
    }
  });

  it('shows Reconnecting only after the socket has been down for more than 5 s', () => {
    const { status } = setup();
    act(() => {
      status.getState().setConnection({ state: 'reconnecting', downSince: Date.now() });
    });
    expect(screen.queryByText('Reconnecting…')).toBeNull();
    act(() => {
      vi.advanceTimersByTime(4_900);
    });
    expect(screen.queryByText('Reconnecting…')).toBeNull();
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.getByRole('status')).toHaveTextContent('Reconnecting…');
    act(() => {
      status.getState().setConnection({ state: 'open', downSince: null });
    });
    expect(screen.queryByText('Reconnecting…')).toBeNull();
  });

  it('shows Reconnecting at once in fallback and never when stopped', () => {
    const { status } = setup();
    act(() => {
      status.getState().setConnection({ state: 'fallback', downSince: Date.now() });
    });
    expect(screen.getByText('Reconnecting…')).toBeVisible();
    act(() => {
      status.getState().setConnection({ state: 'stopped', downSince: Date.now() - 60_000 });
    });
    expect(screen.queryByText('Reconnecting…')).toBeNull();
  });

  it('shows New version available with a Reload button that reloads', async () => {
    vi.useRealTimers();
    const { version, onReload } = setup();
    act(() => {
      version.getState().chunkFailed();
    });
    expect(screen.getByRole('status')).toHaveTextContent('New version available');
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(onReload).toHaveBeenCalledOnce();
  });

  it('blocks with an alert dialog when this client is too old', () => {
    const { version, onReload } = setup({ client: '2026.10.01' });
    act(() => {
      version
        .getState()
        .setBootRelease({ version: '2026.10.23', min_client_version: '2026.10.20' });
    });
    const dialog = screen.getByRole('alertdialog');
    expect(dialog).toHaveAccessibleName('Reload to continue');
    expect(screen.getByRole('button', { name: 'Reload' })).toHaveFocus();
    screen.getByRole('button', { name: 'Reload' }).click();
    expect(onReload).toHaveBeenCalledOnce();
  });

  it('shows Read-only maintenance with the message while it is on', () => {
    const { maintenance } = setup();
    act(() => {
      maintenance.getState().setMaintenance({ read_only: true, message: 'Database upgrade' });
    });
    expect(screen.getByRole('status')).toHaveTextContent('Read-only maintenance');
    expect(screen.getByText('Database upgrade')).toBeVisible();
    act(() => {
      maintenance.getState().setMaintenance({ read_only: false });
    });
    expect(screen.queryByText('Read-only maintenance')).toBeNull();
  });

  it('shows Offline while TanStack says the browser is offline', () => {
    setup();
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(screen.getByRole('status')).toHaveTextContent('Offline');
    act(() => {
      onlineManager.setOnline(true);
    });
    expect(screen.queryByText('Offline')).toBeNull();
  });
});
