import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Calendar } from './calendar';

const zone = process.env.TZ;

afterEach(() => {
  vi.useRealTimers();
  if (zone === undefined) delete process.env.TZ;
  else process.env.TZ = zone;
});

describe('Calendar today', () => {
  it('marks the local day just after local midnight, not the UTC day', () => {
    process.env.TZ = 'Europe/Belgrade'; // UTC+1 on 2026-10-31 (UTC+2 ended 25 Oct): 00:30 local is 23:30 UTC the day before
    vi.useFakeTimers();
    vi.setSystemTime(new Date(2026, 9, 31, 0, 30));
    render(<Calendar value="2026-10-15" onSelect={() => undefined} />);
    const current = document.querySelector('[aria-current="date"]');
    expect(current).not.toBeNull();
    expect(current?.textContent).toBe('31');
    expect(screen.getByText(/October 2026|2026/)).toBeTruthy();
  });
});
