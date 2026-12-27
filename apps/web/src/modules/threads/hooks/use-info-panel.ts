import { useNavigate, useParams } from '@tanstack/react-router';
import { useCallback } from 'react';
import { useThreadSearch } from './use-thread-search';

export interface InfoPanel {
  /** Whether the Info panel is open (`?info=1`). */
  open: boolean;
  toggle: () => void;
  close: () => void;
}

/**
 * The Info panel's state (D12): hidden by default at every width, opened by `?info=1`. It lives in
 * the URL, so a reload or a shared link keeps it and Back closes it. Closing strips the param.
 */
export function useInfoPanel(): InfoPanel {
  const navigate = useNavigate();
  const params = useParams({ strict: false });
  const key = typeof params.key === 'string' ? params.key : undefined;
  const open = useThreadSearch().info === 1;
  const set = useCallback(
    (next: boolean) => {
      const search = (previous: Record<string, unknown>) => {
        const rest: Record<string, unknown> = { ...previous };
        delete rest['info'];
        return next ? { ...rest, info: 1 as const } : rest;
      };
      if (key === undefined) void navigate({ to: '/threads', search });
      else void navigate({ to: '/threads/$key', params: { key }, search });
    },
    [navigate, key],
  );
  const toggle = useCallback(() => {
    set(!open);
  }, [set, open]);
  const close = useCallback(() => {
    set(false);
  }, [set]);
  return { open, toggle, close };
}
