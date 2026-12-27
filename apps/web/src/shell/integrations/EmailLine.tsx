import { Pill } from '@wrapt/ui';
import { ReconnectEmailButton } from '@/shell/mail/ReconnectEmailButton';
import type { EmailState } from '@/shell/mail/types';
import type { Redirect } from './location';
import { StatusPill } from './StatusPill';

/** Where the OAuth return of the Email buttons lands: this page (mockup `mlConnections`). */
export const CONNECTIONS_PATH = '/settings/connections';

/**
 * The Email line of the Google card (ADR-0110, mockup `mlConnections`): whether Wrapt can send
 * from the person's Gmail, and the button that fixes it. `none` has no line (connect Google first).
 */
export function EmailLine({
  state,
  address,
  redirect,
}: {
  state: EmailState;
  address: string;
  redirect?: Redirect;
}) {
  const redirectProps = redirect === undefined ? {} : { redirect };
  switch (state) {
    case 'enabled':
      return (
        <span className="flex flex-wrap items-center gap-2">
          <Pill variant="ship">Enabled</Pill>
          <span className="text-fg-3">
            {'Sends from '}
            <span className="font-mono text-xs">{address}</span>
            {'. Only sending: Wrapt never reads your mail.'}
          </span>
        </span>
      );
    case 'reauth':
      return (
        <span className="flex flex-wrap items-center gap-2">
          <StatusPill badge={{ tone: 'reauth', label: 'Reconnect needed' }} />
          <span className="text-fg-3">Email works again once Google is reconnected.</span>
          <ReconnectEmailButton
            label="Reconnect Google"
            returnTo={CONNECTIONS_PATH}
            size="sm"
            icon={false}
            {...redirectProps}
          />
        </span>
      );
    case 'off':
      return (
        <span className="flex flex-wrap items-center gap-2">
          <Pill variant="draft">Not enabled</Pill>
          <span className="text-fg-3">
            Wrapt asks Google only for permission to send email you write. It never reads your mail.
          </span>
          <ReconnectEmailButton
            label="Enable email"
            returnTo={CONNECTIONS_PATH}
            variant="default"
            size="sm"
            icon={false}
            {...redirectProps}
          />
        </span>
      );
    default:
      return null;
  }
}
