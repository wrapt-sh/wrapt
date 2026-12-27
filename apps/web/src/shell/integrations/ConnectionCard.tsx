import { Button, Icon } from '@wrapt/ui';
import { Copy, Info, Server } from 'lucide-react';
import type { ReactNode } from 'react';
import { WriteGate } from '@/shell/states/WriteGate';
import { formatDate } from '../settings/format';
import type { CatalogEntry, Connection } from './api';
import {
  displayScopes,
  notConfiguredText,
  relativeTime,
  scopesLabel,
  statusPill,
  streamLabel,
  streamState,
} from './format';
import { ProviderMark } from './ProviderMark';
import { StatusPill } from './StatusPill';

const NOTE_TONE: Record<string, string> = {
  needs_reauth: 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]',
  paused: 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]',
  error: 'bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))]',
};
const NOTE_TEXT: Record<string, string> = {
  needs_reauth: 'text-warn-ink',
  paused: 'text-warn-ink',
  error: 'text-bad-ink',
};
const NOTE_ICON: Record<string, string> = {
  needs_reauth: 'text-warn-ink',
  paused: 'text-warn-ink',
  error: 'text-bad-ink',
};
const DOT: Record<string, string> = {
  ok: 'bg-good',
  warn: 'bg-warn',
  rec: 'bg-bad',
  neutral: 'bg-fg-3',
};
const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3 first:pl-0';
const TD = 'border-b border-line px-2.5 py-2 align-middle first:pl-0';

/** The note on the per-person GitHub card (mockup `connCard`). */
const GITHUB_USER_NOTE =
  'Used only to show your name on GitHub activity. Wrapt keeps no GitHub access token.';

const capitalise = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-fg-3">{label}</dt>
      <dd className="m-0 min-w-0">{children}</dd>
    </>
  );
}

/** One connector's connection (or its absence), the mockup's `connCard`. */
export function ConnectionCard({
  entry,
  connection,
  onConnect,
  onReconnect,
  onDisconnect,
  onCopyWebhook,
  extra,
  emailRow,
  now = new Date(),
}: {
  entry: CatalogEntry;
  connection?: Connection | undefined;
  onConnect: () => void;
  onReconnect: () => void;
  onDisconnect: () => void;
  onCopyWebhook: (path: string) => void;
  /** Below the streams of a connected card (the People list of the organization's GitHub). */
  extra?: ReactNode;
  /** The Email line of the person's Google card (ADR-0110); absent for every other card. */
  emailRow?: ReactNode;
  now?: Date;
}) {
  const badge = statusPill(entry, connection);
  const showBody = entry.configured && connection !== undefined;
  const dead = !connection || connection.status === 'revoked' || connection.status === 'expired';
  const urgent = connection?.status === 'needs_reauth' || connection?.status === 'error';
  const scopes = connection ? displayScopes(connection.granted_scopes) : [];
  const label = connection ? `${entry.name} (${connection.display_name})` : entry.name;

  return (
    <section
      aria-label={label}
      className="min-w-0 rounded-lg border border-line bg-surface shadow-sm"
    >
      <div className="flex items-center gap-3 p-3.5">
        <ProviderMark id={entry.id} name={entry.name} mark={entry.mark} logo={entry.logo} />
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <h2 className="text-[14px] font-semibold">{entry.name}</h2>
          <StatusPill badge={badge} />
          {connection?.configured_by_environment && entry.configured && (
            <span className="inline-flex h-5 items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
              <Icon icon={Server} size={14} />
              Configured by environment
            </span>
          )}
        </div>
        <div className="flex flex-none gap-1.5">
          <WriteGate>
            {(disabled) =>
              !entry.configured ? (
                <Button size="sm" disabled aria-describedby={`${entry.id}-not-configured`}>
                  Connect
                </Button>
              ) : dead ? (
                <Button variant="primary" size="sm" disabled={disabled} onClick={onConnect}>
                  Connect
                </Button>
              ) : (
                <>
                  <Button
                    variant={urgent ? 'primary' : 'default'}
                    size="sm"
                    disabled={disabled}
                    onClick={onReconnect}
                  >
                    Reconnect
                  </Button>
                  <Button variant="ghost" size="sm" disabled={disabled} onClick={onDisconnect}>
                    Disconnect
                  </Button>
                </>
              )
            }
          </WriteGate>
        </div>
      </div>
      {!entry.configured && (
        <p
          id={`${entry.id}-not-configured`}
          className="m-0 px-3.5 pb-3.5 pl-14.5 text-[12.5px] text-fg-3"
        >
          {notConfiguredText(entry.name)}
        </p>
      )}
      {showBody && (
        <div className="flex flex-col gap-3 px-3.5 pb-3.5 pl-14.5">
          {connection.status_detail && (
            <div
              className={`flex items-start gap-2 rounded-md px-3 py-2 text-[12.5px] ${NOTE_TONE[connection.status] ?? 'bg-sunken'} ${NOTE_TEXT[connection.status] ?? ''}`}
            >
              <Icon
                icon={Info}
                size={14}
                className={`mt-px flex-none ${NOTE_ICON[connection.status] ?? 'text-fg-3'}`}
              />
              <span>{capitalise(connection.status_detail)}</span>
            </div>
          )}
          {entry.id === 'github_user' && (
            <div className="flex items-start gap-2 rounded-md bg-sunken px-3 py-2 text-[12.5px]">
              <Icon icon={Info} size={14} className="mt-px flex-none text-fg-3" />
              <span>{GITHUB_USER_NOTE}</span>
            </div>
          )}
          <dl className="m-0 grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
            <Row label="Account">
              {connection.display_name}
              {entry.auth_mode === 'app_installation' && (
                <span className="text-fg-3">
                  {' · installation '}
                  <span className="font-mono text-xs">{connection.external_account_id}</span>
                </span>
              )}
              <span className="text-fg-3">{` · connected ${formatDate(connection.created_at)}`}</span>
            </Row>
            {scopes.length > 0 && (
              <Row label={scopesLabel(entry)}>
                <span className="flex flex-wrap gap-1.25">
                  {scopes.map((scope) => (
                    <span
                      key={scope}
                      className="inline-flex h-5 items-center rounded-sm bg-sunken px-2 font-mono text-[11px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]"
                    >
                      {scope}
                    </span>
                  ))}
                </span>
              </Row>
            )}
            {emailRow && <Row label="Email">{emailRow}</Row>}
            <Row label="Owner">
              {connection.scope_kind === 'org' ? 'Organization' : (connection.owner?.name ?? 'You')}
            </Row>
            <Row label="Last error">
              {connection.last_error ? (
                <span className="font-mono text-xs text-bad-ink">{connection.last_error}</span>
              ) : (
                <span className="text-fg-3">None</span>
              )}
            </Row>
            {connection.webhook_path && (
              <Row label="Webhook path">
                <span className="flex min-w-0 items-center gap-2">
                  <span className="font-mono text-xs">{connection.webhook_path}</span>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label="Copy the webhook path"
                    onClick={() => {
                      onCopyWebhook(connection.webhook_path ?? '');
                    }}
                  >
                    <Icon icon={Copy} size={14} />
                  </Button>
                </span>
              </Row>
            )}
          </dl>
          {entry.streams.length > 0 && (
            <table className="w-full table-fixed border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={`${TH} w-[40%]`}>Sync stream</th>
                  <th className={`${TH} w-[16%]`}>State</th>
                  <th className={`${TH} w-[20%]`}>Last sync</th>
                  <th className={TH}>Last error</th>
                </tr>
              </thead>
              <tbody className="[&_tr:last-child_td]:border-b-0">
                {connection.streams.map((s) => {
                  const state = streamState(s.status);
                  return (
                    <tr key={s.stream}>
                      <td className={TD}>
                        {streamLabel(s.stream)}{' '}
                        <span className="font-mono text-[11px] text-fg-3">{s.stream}</span>
                      </td>
                      <td className={TD}>
                        <span
                          aria-hidden="true"
                          className={`mr-1.5 inline-block size-1.5 rounded-full ${DOT[state.tone] ?? ''}`}
                        />
                        {state.label}
                      </td>
                      <td className={TD}>
                        {s.last_success_at ? (
                          <span title={formatDate(s.last_success_at)}>
                            {relativeTime(s.last_success_at, now)}
                          </span>
                        ) : (
                          <span className="text-fg-3">Never</span>
                        )}
                      </td>
                      <td className={TD}>
                        {s.last_error ? (
                          <span className="font-mono text-xs text-bad-ink">{s.last_error}</span>
                        ) : (
                          <span className="text-fg-3">–</span>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
          {extra}
        </div>
      )}
    </section>
  );
}
