import { Button, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Copy } from 'lucide-react';
import { notify, useAwaitsAdminSetup } from '@/shell/sdk';
import { consentRows, trackerSnippet } from '../format';
import { ADMIN_HREF } from '../permissions';
import type { WebProperty } from '../types';
import { AwaitsSetup } from './AwaitsSetup';
import { Panel } from './parts';

/**
 * The empty state of a property that has no reports yet (PRD-06 section 6): the tracker snippet and
 * the consent configuration. Admins get a link to the admin section to change it, and to the setup,
 * which also has the forwarding rule. Before anybody set it up, everybody else reads who can.
 */
export function EmptyOverview({ property, admin }: { property: WebProperty; admin: boolean }) {
  const awaits = useAwaitsAdminSetup('web');
  const key = property.browser_key ?? '';
  const snippet = trackerSnippet(key === '' ? 'BROWSER_KEY' : key);
  const copy = (): void => {
    void navigator.clipboard.writeText(snippet).then(() => {
      notify({ title: 'Copied' });
    });
  };
  if (awaits) return <AwaitsSetup />;
  return (
    <div className="grid grid-cols-1 gap-4 min-[900px]:grid-cols-2">
      <div className="flex flex-col gap-1 text-md min-[900px]:col-span-2">
        <p className="font-medium text-fg">No visits recorded yet</p>
        <p className="max-w-prose text-fg-3">
          Paste the tracker below into the pages of your site. Visits, sign-ups and conversions
          appear here once the first ones arrive. If none show up after that, ask an admin whether
          analytics storage is set up on this server.
        </p>
        {admin ? (
          <p>
            <Link
              to="/web"
              search={{ setup: 1, property: property.slug }}
              className="text-accent-ink hover:underline"
            >
              Set up Web analytics
            </Link>
          </p>
        ) : null}
      </div>
      <Panel
        title="Tracker"
        actions={
          <Button size="sm" disabled={key === ''} onClick={copy}>
            <Icon icon={Copy} size={14} />
            Copy
          </Button>
        }
      >
        <pre
          aria-label="Tracker snippet"
          className="overflow-x-auto rounded-sm bg-sunken px-3 py-2.5 font-mono text-[12px] leading-relaxed whitespace-pre-wrap break-all"
        >
          <code>{snippet}</code>
        </pre>
      </Panel>
      <Panel
        title="Consent"
        actions={
          admin ? (
            <Link
              to="/admin/$section"
              params={{ section: ADMIN_HREF.slice('/admin/'.length) }}
              className="text-sm text-accent-ink hover:underline"
            >
              Edit in admin
            </Link>
          ) : null
        }
      >
        <ul className="flex flex-col">
          {consentRows(property.consent_policy).map((row) => (
            <li
              key={row.label}
              className="flex items-center gap-2.5 border-t border-line py-2 first:border-t-0"
            >
              {row.label} · {row.mode}
            </li>
          ))}
        </ul>
      </Panel>
    </div>
  );
}
