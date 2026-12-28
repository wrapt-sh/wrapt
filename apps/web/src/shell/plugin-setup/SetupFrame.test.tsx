import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { SetupHead } from './parts';
import { unmountAsReload } from '@/test/setup-reload';
import { reloadPage } from './reload';
import { SetupFrame, type SetupStep } from './SetupFrame';

vi.mock('./reload', () => ({ reloadPage: vi.fn(() => Promise.resolve()) }));

const step = (id: string, over: Partial<SetupStep> = {}): SetupStep => ({
  id,
  label: id,
  content: <SetupHead title={`Question ${id}`} />,
  ...over,
});

const heading = (name: string) => screen.findByRole('heading', { level: 2, name });
const button = (name: string) => screen.getByRole('button', { name });

function open(steps: readonly SetupStep[], { again = false } = {}) {
  const onEnd = vi.fn(() => Promise.resolve());
  render(<SetupFrame title="the CRM" steps={steps} again={again} onEnd={onEnd} />);
  return { onEnd, user: userEvent.setup() };
}

describe('the frame of a setup', () => {
  it('asks one question at a time, goes back and ends with the last button', async () => {
    const { onEnd, user } = open([step('a'), step('b', { next: 'Open the CRM' })]);
    expect(await heading('Question a')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
    await user.click(button('Continue'));
    expect(await heading('Question b')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Skip for now' })).toBeNull();
    await user.click(button('Back'));
    expect(await heading('Question a')).toBeVisible();
    await user.click(button('Continue'));
    await user.click(button('Open the CRM'));
    expect(onEnd).toHaveBeenCalledExactlyOnceWith('done');
  });

  it('is skipped from any question but the last', async () => {
    const { onEnd, user } = open([step('a'), step('b'), step('c')]);
    await user.click(button('Continue'));
    await user.click(button('Skip for now'));
    expect(onEnd).toHaveBeenCalledExactlyOnceWith('skipped');
  });

  it('says Close when it was opened from the settings', () => {
    open([step('a'), step('b')], { again: true });
    expect(button('Close')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Skip for now' })).toBeNull();
  });

  it('leaves one question open and goes on', async () => {
    const { onEnd, user } = open([step('a', { waiting: true, later: 'Connect later' }), step('b')]);
    expect(button('Continue')).toBeDisabled();
    await user.click(button('Connect later'));
    expect(await heading('Question b')).toBeVisible();
    expect(onEnd).not.toHaveBeenCalled();
  });

  it('saves an answer when its question is left, and stays with the reason when that fails', async () => {
    const save = vi
      .fn<() => Promise<unknown>>()
      .mockRejectedValueOnce(new Error('no'))
      .mockResolvedValueOnce(undefined);
    const { user } = open([
      step('a', { onNext: save, describe: () => 'Somebody else changed this.' }),
      step('b'),
    ]);
    await user.click(button('Continue'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Somebody else changed this.');
    expect(await heading('Question a')).toBeVisible();
    await user.click(button('Continue'));
    expect(await heading('Question b')).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('works with the keyboard: Enter goes on, and each new question takes the focus', async () => {
    const { user } = open([
      step('a', { content: <input aria-label="Address" /> }),
      step('b', { content: <input aria-label="Name" data-first-field="" /> }),
      step('c'),
    ]);
    // The first question does not take the focus from where the person was.
    expect(document.body).toHaveFocus();
    await user.click(screen.getByLabelText('Address'));
    await user.keyboard('{Enter}');
    expect(await screen.findByLabelText('Name')).toHaveFocus();
    await user.keyboard('{Enter}');
    await heading('Question c');
    expect(screen.getByRole('region', { name: 'Set up the CRM' })).toHaveFocus();
  });

  it('moves the focus when a question changes what it shows', async () => {
    function Changing() {
      const [connected, setConnected] = useState(false);
      return (
        <SetupFrame
          title="the CRM"
          again={false}
          onEnd={() => Promise.resolve()}
          steps={[
            step('a', {
              view: connected ? 'products' : 'connect',
              content: connected ? (
                <SetupHead title="What do you sell?" />
              ) : (
                <button
                  type="button"
                  onClick={() => {
                    setConnected(true);
                  }}
                >
                  Connect
                </button>
              ),
            }),
          ]}
        />
      );
    }
    render(<Changing />);
    await userEvent.setup().click(button('Connect'));
    await heading('What do you sell?');
    expect(screen.getByRole('region', { name: 'Set up the CRM' })).toHaveFocus();
  });

  it('goes back to an answered question from its dot, and never ahead', async () => {
    const { user } = open([step('a'), step('b'), step('c')]);
    await user.click(button('Continue'));
    const dots = screen.getByRole('navigation', { name: 'Progress' });
    const [first, , third] = [...dots.querySelectorAll('button')];
    expect(third).toBeDisabled();
    if (first === undefined) throw new Error('no dots');
    await user.click(first);
    expect(await heading('Question a')).toBeVisible();
  });

  it('ends once, however often the button is pressed', async () => {
    let finish: () => void = () => undefined;
    const onEnd = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    render(
      <SetupFrame title="x" steps={[step('a', { next: 'Open' })]} again={false} onEnd={onEnd} />,
    );
    const user = userEvent.setup();
    await user.click(button('Open'));
    expect(button('Open')).toBeDisabled();
    await user.click(button('Open'));
    finish();
    await waitFor(() => {
      expect(button('Open')).toBeEnabled();
    });
    expect(onEnd).toHaveBeenCalledOnce();
  });

  it('goes on at the same question when the page loads again', async () => {
    const steps = [step('a'), step('b'), step('c')];
    const { user } = open(steps);
    await user.click(button('Continue'));
    expect(await heading('Question b')).toBeVisible();
    unmountAsReload(cleanup);
    open(steps);
    expect(await heading('Question b')).toBeVisible();
    // Another page's setup, or this one after it was left, starts at its first question.
    unmountAsReload(cleanup);
    window.history.pushState(null, '', '/other');
    open(steps);
    expect(await heading('Question a')).toBeVisible();
    window.history.pushState(null, '', '/');
    cleanup();
    open(steps);
    expect(await heading('Question a')).toBeVisible();
  });

  it('starts at the first question when the remembered one is not asked any more', async () => {
    const { user } = open([step('a'), step('b'), step('c')]);
    await user.click(button('Continue'));
    unmountAsReload(cleanup);
    open([step('a'), step('c')]);
    expect(await heading('Question a')).toBeVisible();
  });

  it('loads the page again when an answer changed what the person may see', async () => {
    const steps = [step('a', { onNext: () => Promise.resolve('reload') }), step('b')];
    const { user } = open(steps);
    await user.click(button('Continue'));
    await waitFor(() => {
      expect(reloadPage).toHaveBeenCalledOnce();
    });
    unmountAsReload(cleanup);
    open(steps);
    expect(await heading('Question b')).toBeVisible();
  });

  it('leaves the reason to the step when the step says it itself', async () => {
    const { user } = open([
      step('a', { onNext: () => Promise.reject(new Error('no')), describe: () => null }),
      step('b'),
    ]);
    await user.click(button('Continue'));
    await waitFor(() => {
      expect(button('Continue')).toBeEnabled();
    });
    expect(screen.queryByRole('alert')).toBeNull();
    expect(await heading('Question a')).toBeVisible();
  });
});
