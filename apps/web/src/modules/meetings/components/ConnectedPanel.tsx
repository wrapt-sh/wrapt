import { Icon, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Calendar, FileText } from 'lucide-react';
import { useCurrentUser } from '@/shell/sdk';
import { connectionStatusLabel, isConnected, providerLabel, providerPurpose } from '../format';
import type { RecorderConnection } from '../types';
import { Panel } from './Panel';

const MARKS: Record<string, typeof FileText | undefined> = { granola: FileText, google: Calendar };

/**
 * Where to fix a connection: Granola is the company's (Admin, Integrations: admins only), Google
 * Calendar is each person's own (Settings, My connections).
 */
function fixLink(
  connection: RecorderConnection,
  admin: boolean,
): { to: '/admin/$section' | '/settings/$section'; section: string; label: string } | undefined {
  const label = connection.status === 'attention' ? 'Reconnect' : 'Connect';
  if (connection.provider === 'google')
    return { to: '/settings/$section', section: 'connections', label };
  if (connection.provider === 'granola' && admin)
    return { to: '/admin/$section', section: 'integrations', label };
  return undefined;
}

function Status({ status }: { status: string }) {
  const label = connectionStatusLabel(status);
  if (isConnected(status)) return <Pill variant="run">{label}</Pill>;
  if (status === 'attention') return <Pill variant="idle">{label}</Pill>;
  return <Pill>{label}</Pill>;
}

/** The mockup's Connected panel: one row per source, its purpose and a status pill. */
export function ConnectedPanel({ connections }: { connections: readonly RecorderConnection[] }) {
  const admin = useCurrentUser().role === 'admin';
  return (
    <Panel title="Connected">
      <ul className="flex flex-col">
        {connections.map((c) => {
          const fix = isConnected(c.status) ? undefined : fixLink(c, admin);
          const mark = MARKS[c.provider] ?? FileText;
          return (
            <li
              key={c.provider}
              aria-label={providerLabel(c.provider)}
              className="flex min-w-0 items-center gap-2.5 border-t border-line py-2 first:border-t-0"
            >
              <Icon icon={mark} size={16} className="text-fg-2" />
              <div className="min-w-0 flex-1">
                <div>{providerLabel(c.provider)}</div>
                <div className="text-xs text-fg-3">{providerPurpose(c.provider)}</div>
              </div>
              {fix && (
                <Link
                  to={fix.to}
                  params={{ section: fix.section }}
                  className="text-sm text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent"
                >
                  {fix.label}
                </Link>
              )}
              <Status status={c.status} />
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}
