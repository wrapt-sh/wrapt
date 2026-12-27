import { Button, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { ArrowLeft } from 'lucide-react';
import { goalsQuery, visitorQuery } from '../api';
import { lastSeenText } from '../format';
import type { VisitorSession, VisitorTouch, VisitorView as View, WebProperty } from '../types';
import { CrmChip } from './CompanyChip';
import { FailedRead, NO_PII } from './CompanyCells';
import { Tile } from './OverviewReport';
import { Panel } from './parts';

const humanize = (slug: string): string => {
  const words = slug.replace(/_/g, ' ').trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
};

const sourceOf = (t: Pick<VisitorTouch, 'source' | 'medium'>): string =>
  [t.source, t.medium].filter((x) => x !== '').join(' / ');

function Touch({
  label,
  touch,
  tz,
}: {
  label: string;
  touch: VisitorTouch | null | undefined;
  tz: string;
}) {
  return (
    <Tile label={label} value={<span className="text-[15px]">{touch ? touch.channel : '–'}</span>}>
      {touch ? (
        <span className="text-[12px] text-fg-2">
          {[sourceOf(touch), touch.landing_path, lastSeenText(touch.at, tz)]
            .filter((x) => x !== '')
            .join(' · ')}
        </span>
      ) : null}
    </Tile>
  );
}

/**
 * The visitor view (WEB-FR-41, `?visitor=`) inside the company drawer: the person's name and
 * email, the first and last non-direct touch (the server decides which), the sessions with their
 * source, pages and events, and the goals they reached. Needs `dc:analytics.pii`; the server
 * answers 403 `pii_required` otherwise, which this shows as the access line.
 */
export function VisitorView({
  property,
  person,
  companyName,
  onBack,
}: {
  property: WebProperty;
  person: string;
  companyName: string | undefined;
  onBack: () => void;
}) {
  const query = useQuery(visitorQuery(property.slug, person));
  const goals = useQuery(goalsQuery(property.slug));
  const goalName = (slug: string): string =>
    goals.data?.items.find((g) => g.slug === slug)?.name ?? humanize(slug);
  const view = query.data;
  const title = view ? (view.person.name ?? view.person.email ?? 'Visitor') : 'Visitor';
  const forbidden =
    query.isError &&
    (query.error as { problem?: { code?: string; reason?: string } } | null)?.problem?.reason ===
      'pii_required';
  return (
    <DrawerContent aria-label={title}>
      <DrawerHeader>
        <DrawerTitle>{title}</DrawerTitle>
      </DrawerHeader>
      <DrawerBody>
        <div>
          <Button size="sm" variant="ghost" onClick={onBack}>
            <Icon icon={ArrowLeft} size={14} />
            {companyName ?? 'Company'}
          </Button>
        </div>
        {forbidden ? (
          <p className="text-fg-3">{NO_PII}</p>
        ) : query.isError ? (
          <FailedRead error={query.error} what="visitor" onRetry={() => void query.refetch()} />
        ) : view === undefined ? (
          <p role="status" className="text-fg-3">
            Loading
          </p>
        ) : (
          <Journey view={view} tz={property.timezone} goalName={goalName} />
        )}
      </DrawerBody>
    </DrawerContent>
  );
}

function Journey({
  view,
  tz,
  goalName,
}: {
  view: View;
  tz: string;
  goalName: (slug: string) => string;
}) {
  const p = view.person;
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        {p.email ? <span className="text-fg-2">{p.email}</span> : null}
        {p.crm_person_key ? <CrmChip refId={p.crm_person_key} /> : null}
        {view.company ? <CrmChip refId={view.company.key} title={view.company.name} /> : null}
      </div>
      <div className="grid grid-cols-1 rounded-lg border border-line bg-surface shadow-sm @min-[480px]:grid-cols-2">
        <Touch label="First touch" touch={p.first_touch} tz={tz} />
        <Touch label="Last touch" touch={p.last_touch} tz={tz} />
      </div>
      <Panel title="Sessions">
        {view.sessions.length === 0 ? (
          <p className="text-fg-3">No sessions in this range</p>
        ) : (
          <ul className="flex flex-col">
            {view.sessions.map((s) => (
              <SessionItem key={s.session_key} s={s} tz={tz} goalName={goalName} />
            ))}
          </ul>
        )}
      </Panel>
    </>
  );
}

function SessionItem({
  s,
  tz,
  goalName,
}: {
  s: VisitorSession;
  tz: string;
  goalName: (slug: string) => string;
}) {
  const source = s.utm_source || s.referrer_domain;
  const paths = [...new Set(s.pages.map((pg) => pg.path))];
  return (
    <li className="grid gap-1 border-t border-line py-2.5 text-[12.5px] first:border-t-0">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
        <span className="font-medium">{lastSeenText(s.started_at, tz)}</span>
        <span className="text-fg-2">{s.channel}</span>
        {source ? <span className="text-fg-3">{source}</span> : null}
        {s.company_hidden ? <span className="text-fg-3">Company hidden</span> : null}
        {s.goals.map((g) => (
          <span key={g} className="rounded-sm bg-sunken px-1.5 py-px text-[11.5px] text-fg-2">
            {goalName(g)}
          </span>
        ))}
      </div>
      <div className="font-mono text-[11.5px] break-all text-fg-2">{paths.join(', ')}</div>
      {s.events.length > 0 ? (
        <div className="font-mono text-[11.5px] break-all text-fg-3">
          {[...new Set(s.events.map((e) => e.event))].join(', ')}
        </div>
      ) : null}
    </li>
  );
}
