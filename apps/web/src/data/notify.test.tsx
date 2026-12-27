import { Toaster } from '@wrapt/ui';
import { act, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { notify, takeNotifications } from './notify';
import { ToastBridge } from './ToastBridge';

describe('notify', () => {
  it('keeps a notification key and action in the app queue until it is drained', () => {
    const onClick = () => undefined;
    const input = { key: 'inbox.undo', title: 'Done', action: { label: 'Undo', onClick } };
    notify(input);
    expect(takeNotifications()).toEqual([input]);
    expect(takeNotifications()).toEqual([]);
  });

  it('replaces the first Undo toast when another done succeeds', async () => {
    render(
      <Toaster>
        <ToastBridge />
      </Toaster>,
    );
    act(() => {
      notify({
        key: 'inbox.undo',
        title: 'Done',
        action: { label: 'Undo', onClick: () => undefined },
      });
    });
    expect(await screen.findByText('Done')).toBeInTheDocument();
    act(() => {
      notify({
        key: 'inbox.undo',
        title: 'Marked 2 done',
        action: { label: 'Undo', onClick: () => undefined },
      });
    });
    expect(await screen.findByText('Marked 2 done')).toBeInTheDocument();
    expect(await screen.findAllByRole('button', { name: 'Undo' })).toHaveLength(1);
  });

  it('shows a toast from outside React', async () => {
    render(
      <Toaster>
        <ToastBridge />
      </Toaster>,
    );
    act(() => {
      notify({ title: 'Saved', description: 'Title updated' });
    });
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    expect(screen.getByText('Title updated')).toBeInTheDocument();
  });

  it('keeps a toast raised before the bridge mounted and shows it once', async () => {
    notify({ title: 'Early toast' });
    const view = render(
      <Toaster>
        <ToastBridge />
      </Toaster>,
    );
    expect(await screen.findAllByText('Early toast')).toHaveLength(1);
    view.unmount();
    render(
      <Toaster>
        <ToastBridge />
      </Toaster>,
    );
    expect(screen.queryByText('Early toast')).toBeNull();
  });

  it('runs the action of a toast', async () => {
    let retried = 0;
    render(
      <Toaster>
        <ToastBridge />
      </Toaster>,
    );
    act(() => {
      notify({
        title: 'Could not save',
        action: {
          label: 'Retry',
          onClick: () => {
            retried += 1;
          },
        },
      });
    });
    (await screen.findByRole('button', { name: 'Retry' })).click();
    expect(retried).toBe(1);
  });
});
