import { useQuery } from '@tanstack/react-query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { useEffect, useMemo, useRef } from 'react';
import { notify } from '@/data/notify';
import { useShellServices } from '@/shell/services';
import { reasonMessage } from './format';
import { catalogQuery } from './queries';

/**
 * The screens a consent may return to (`RETURN_TO_PREFIXES` of the integrations service) that do
 * not read the OAuth return themselves: the mail return screens, which only reopen the kept draft
 * (ADR-0110 §8). Settings → Connections, Admin → Integrations, Move, setup, the
 * first-run checklist and Admin → Runners say what happened on their own, so they are not here.
 * A prefix without a trailing `/` must end there or go on with `/`, as on the server.
 */
const MAIL_RETURN_PREFIXES = ['/crm/', '/campaigns/', '/review', '/inbox/review', '/r/'] as const;

/** The OAuth return's own query params. */
const RETURN_PARAMS = ['oauth', 'reason', 'provider', 'connection', 'email'] as const;

export interface MailReturnFailure {
  reason: string | undefined;
  provider: string | undefined;
  /** The same address without the return params. */
  rest: string;
}

/** The failed OAuth return in `href` when it landed on a mail return screen, else `null`. */
export function mailReturnFailure(href: string): MailReturnFailure | null {
  const url = new URL(href, 'http://wrapt.invalid');
  const onMailScreen = MAIL_RETURN_PREFIXES.some((prefix) => {
    if (!url.pathname.startsWith(prefix)) return false;
    const rest = url.pathname.slice(prefix.length);
    return prefix.endsWith('/') || rest === '' || rest.startsWith('/');
  });
  if (!onMailScreen || url.searchParams.get('oauth') !== 'failed') return null;
  const reason = url.searchParams.get('reason') ?? undefined;
  const provider = url.searchParams.get('provider') ?? undefined;
  for (const name of RETURN_PARAMS) url.searchParams.delete(name);
  return { reason, provider, rest: `${url.pathname}${url.search}${url.hash}` };
}

/**
 * A failed consent comes back to the page it started from (ADR-0015, amendment of 2026-12-17). On
 * a mail return screen the frame says why, in one toast like Settings → Connections, and takes the
 * return params out of the address (replace), so a reload does not say it again. Waits for the
 * catalog so the toast can name the provider.
 */
export function OAuthFailureNotice() {
  const { api } = useShellServices();
  const router = useRouter();
  const href = useRouterState({ select: (s) => s.location.href });
  const failure = useMemo(() => mailReturnFailure(href), [href]);
  const catalog = useQuery({ ...catalogQuery(api), enabled: failure !== null });
  const waiting = failure !== null && catalog.isPending;
  const handled = useRef<string | null>(null);

  useEffect(() => {
    if (failure === null || waiting || handled.current === href) return;
    handled.current = href;
    const name =
      catalog.data?.find((c) => c.id === failure.provider)?.name ??
      failure.provider ??
      'The provider';
    notify({ title: reasonMessage(failure.reason, name, `${name} sign-in failed. Try again.`) });
    void router.navigate({ href: failure.rest, replace: true });
  }, [failure, waiting, href, catalog.data, router]);

  return null;
}
