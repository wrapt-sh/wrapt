import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MovedPage } from './MovedPage';

const NOW = Date.parse('2026-10-20T10:00:00Z');
const props = { movedTo: 'https://wrapt.northwind.example', now: () => NOW };

describe('MovedPage (OV4f D12)', () => {
  it('confirmed: the address and the deletion date, no warning', () => {
    render(<MovedPage {...props} fallbackDeleteAt="2026-11-19T08:10:00Z" commitAcked={true} />);
    expect(screen.getByText(/now runs at https:\/\/wrapt\.northwind\.example/)).toBeVisible();
    expect(screen.getByText('The copy on this computer is deleted on 19 Nov 2026.')).toBeVisible();
    expect(screen.queryByText(/has not confirmed/)).toBeNull();
  });

  it('not confirmed yet: says so with the date and points at move reopen, not accept', () => {
    render(<MovedPage {...props} fallbackDeleteAt="2026-11-19T08:10:00Z" commitAcked={false} />);
    expect(screen.getByText('The new server has not confirmed the move yet.')).toBeVisible();
    expect(screen.getByText(/deleted on 19 Nov 2026/, { selector: 'span' })).toBeVisible();
    expect(screen.getByText('wrapt-server move reopen')).toBeVisible();
    expect(screen.queryByText('wrapt-server move accept')).toBeNull();
  });

  it('not confirmed with 7 days or less left: the warning names reopen and accept', () => {
    render(<MovedPage {...props} fallbackDeleteAt="2026-10-27T10:00:00Z" commitAcked={false} />);
    expect(screen.getByText('wrapt-server move reopen')).toBeVisible();
    expect(screen.getByText('wrapt-server move accept')).toBeVisible();
  });

  it('confirmed with a near date: no warning', () => {
    render(<MovedPage {...props} fallbackDeleteAt="2026-10-22T10:00:00Z" commitAcked={true} />);
    expect(screen.queryByText('wrapt-server move accept')).toBeNull();
  });

  it('an older server (no extensions): the plain text', () => {
    render(<MovedPage {...props} fallbackDeleteAt={undefined} commitAcked={undefined} />);
    expect(
      screen.getByText('The copy on this computer is kept for up to 30 days, then deleted.'),
    ).toBeVisible();
    expect(screen.queryByText(/has not confirmed/)).toBeNull();
  });
});
