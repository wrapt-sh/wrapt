import { act, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { notify } from '@/data/notify';
import { LazyToaster } from './LazyToaster';

describe('LazyToaster', () => {
  it('loads the toast viewport on the first notify and shows the toast', async () => {
    render(<LazyToaster />);
    expect(document.querySelector('[data-slot="toast-viewport"]')).toBeNull();
    act(() => {
      notify({ title: 'Saved' });
    });
    expect(await screen.findByText('Saved')).toBeInTheDocument();
  });

  it('shows a toast raised before the frame mounted', async () => {
    notify({ title: 'Raised early' });
    render(<LazyToaster />);
    expect(await screen.findByText('Raised early')).toBeInTheDocument();
  });
});
