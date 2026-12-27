import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ComposePrefill } from '../model/compose';

const viewer = { id: 'u-1', role: 'member' as 'admin' | 'member' | 'guest' };
const dialog = vi.fn();
const draft = { waiting: false };
const plugins = { mail: true };
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  usePluginEnabled: (plugin: string) => (plugin === 'mail' ? plugins.mail : true),
  useCurrentUser: () => viewer,
  hasDraft: () => draft.waiting,
  ComposeEmailDialog: (props: Record<string, unknown>) => {
    dialog(props);
    return props['open'] ? <div role="dialog" aria-label="New email" /> : null;
  },
}));

const { SendEmailButton } = await import('./SendEmailButton');

const prefill: ComposePrefill = {
  to: [{ name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' }],
  srcLabel: 'From Jonas Weber, CRM person',
  sourceRef: { kind: 'crm_person', ref: 'P-12' },
  subjectRefs: ['P-12', 'C-4'],
};

afterEach(() => {
  cleanup();
  dialog.mockClear();
  viewer.role = 'member';
  draft.waiting = false;
  plugins.mail = true;
});

describe('SendEmailButton', () => {
  it('opens the dialog prefilled, with the CRM source and keys', async () => {
    render(<SendEmailButton prefill={prefill} />);
    expect(screen.queryByRole('dialog')).toBeNull();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Send email' }));
    expect(screen.getByRole('dialog', { name: 'New email' })).toBeInTheDocument();
    const props = dialog.mock.lastCall?.[0] as Record<string, unknown>;
    expect(props).toMatchObject({
      open: true,
      to: prefill.to,
      srcLabel: 'From Jonas Weber, CRM person',
      sourceRef: { kind: 'crm_person', ref: 'P-12' },
      subjectRefs: ['P-12', 'C-4'],
    });
    expect(props['ctx']).toBeUndefined();
  });

  it('shows no button and no dialog while Mail is not enabled (PL7)', () => {
    plugins.mail = false;
    draft.waiting = true;
    render(<SendEmailButton prefill={prefill} />);
    expect(screen.queryByRole('button', { name: 'Send email' })).toBeNull();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(dialog).not.toHaveBeenCalled();
  });

  it('passes the context tag and the subject of a company', async () => {
    render(
      <SendEmailButton
        prefill={{ ...prefill, ctx: 'Kestrel Robotics', subject: 'Kestrel Robotics: ' }}
      />,
    );
    await userEvent.setup().click(screen.getByRole('button', { name: 'Send email' }));
    expect(dialog.mock.lastCall?.[0]).toMatchObject({
      ctx: 'Kestrel Robotics',
      subject: 'Kestrel Robotics: ',
    });
  });

  it('reopens the dialog when a draft waited across the Google redirect', () => {
    draft.waiting = true;
    render(<SendEmailButton prefill={prefill} />);
    expect(screen.getByRole('dialog', { name: 'New email' })).toBeInTheDocument();
  });

  it('shows no button to a guest', () => {
    viewer.role = 'guest';
    render(<SendEmailButton prefill={prefill} />);
    expect(screen.queryByRole('button', { name: 'Send email' })).toBeNull();
  });
});
