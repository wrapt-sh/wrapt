import { renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useViewerZone } from './use-viewer-zone';

const settings: {
  preferences: { time_zone: string | null };
  user: { timezone: string | null };
} = vi.hoisted(() => ({
  preferences: { time_zone: 'Pacific/Kiritimati' },
  user: { timezone: 'Pacific/Pago_Pago' },
}));
vi.mock('@tanstack/react-router', () => ({
  useRouteContext: () => ({ shell: { bootstrap: settings } }),
}));
describe('viewer zone (WK1c D12)', () => {
  it('prefers the profile preference, then identity, then the browser', () => {
    const { result, rerender } = renderHook(useViewerZone);
    expect(result.current).toBe('Pacific/Kiritimati');
    settings.preferences.time_zone = null;
    rerender();
    expect(result.current).toBe('Pacific/Pago_Pago');
    settings.user.timezone = null;
    rerender();
    expect(result.current).toBe(Intl.DateTimeFormat().resolvedOptions().timeZone);
  });
});
