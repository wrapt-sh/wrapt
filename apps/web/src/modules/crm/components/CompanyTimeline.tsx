import { Button, cn, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import {
  FileText,
  Radio,
  RefreshCw,
  Send,
  SquareCheck,
  Users,
  Video,
  type LucideIcon,
} from 'lucide-react';
import { Fragment, useState, type ReactNode } from 'react';
import { PersonName, usePluginEnabled } from '@/shell/sdk';
import { pipelineQuery, timelineQuery } from '../api';
import { fmtDate } from '../format';
import { usePagedList } from '../hooks/usePagedList';
import {
  TIMELINE_KINDS,
  type Pipeline,
  type SignalModule,
  type TimelineItem,
  type TimelineKind,
} from '../types';
import { Dsec } from './Dsec';
import { SIGNAL_SOURCE } from './signal-source';
import { SignalText } from './SignalRow';
import { NamedChip } from './NamedChip';
import { describeEmail, describeItem, emailLine, type TimelineGlyph } from './timeline-format';

const GLYPH: Record<TimelineGlyph, LucideIcon> = {
  crm: Users,
  meeting: Video,
  task: SquareCheck,
  note: FileText,
  enrichment: RefreshCw,
  email: Send,
};

const KIND_LABEL: Record<TimelineKind, string> = {
  crm: 'CRM',
  meeting: 'Meetings',
  task: 'Tasks',
  note: 'Notes',
  signal: 'Signals',
  web: 'Web',
  product: 'Product',
  revenue: 'Revenue',
  ab: 'A/B',
};

const CHIP =
  'inline-flex h-6 items-center rounded-full border border-line-2 px-2.5 text-xs font-medium text-fg-2 hover:bg-hover aria-pressed:border-transparent aria-pressed:bg-accent-soft aria-pressed:text-accent-ink focus-visible:outline-2 focus-visible:outline-accent';

/**
 * The kinds that count: a filter picked before its plugin went off (Meetings, Notes, Web Analytics, Product Analytics, A/B Tests) is
 * neither sent nor shown as selected.
 */
export function visibleKinds(
  kinds: readonly TimelineKind[],
  on: { meetings: boolean; web: boolean; product: boolean; ab: boolean; notes?: boolean },
): TimelineKind[] {
  return kinds.filter(
    (k) =>
      (k !== 'meeting' || on.meetings) &&
      (k !== 'web' || on.web) &&
      (k !== 'product' || on.product) &&
      (k !== 'ab' || on.ab) &&
      (k !== 'note' || on.notes !== false),
  );
}

/** The kind filter: "All" or any of the groups the read takes (`?kinds=`). */
export function KindChips({
  kinds,
  onChange,
}: {
  kinds: readonly TimelineKind[];
  onChange: (kinds: TimelineKind[]) => void;
}) {
  // The Meetings and Notes chips filter on plugins that may be off (PL5, PL7 Notes).
  const meetings = usePluginEnabled('meetings');
  const notes = usePluginEnabled('notes');
  // The Web chip filters on the Web Analytics plugin, which may be off (PL7).
  const web = usePluginEnabled('web-analytics');
  // The Product chip filters on the Product Analytics plugin, which may be off (PL7).
  const product = usePluginEnabled('product-analytics');
  // The A/B chip filters on the A/B Tests plugin, which may be off (PL7).
  const ab = usePluginEnabled('ab-tests');
  return (
    <div role="group" aria-label="Timeline kinds" className="flex flex-wrap items-center gap-1.5">
      <button
        type="button"
        aria-pressed={kinds.length === 0}
        className={CHIP}
        onClick={() => {
          onChange([]);
        }}
      >
        All
      </button>
      {TIMELINE_KINDS.filter(
        (kind) =>
          (kind !== 'meeting' || meetings) &&
          (kind !== 'web' || web) &&
          (kind !== 'product' || product) &&
          (kind !== 'ab' || ab) &&
          (kind !== 'note' || notes),
      ).map((kind) => (
        <button
          key={kind}
          type="button"
          aria-pressed={kinds.includes(kind)}
          className={CHIP}
          onClick={() => {
            const next = kinds.includes(kind) ? kinds.filter((k) => k !== kind) : [...kinds, kind];
            onChange(TIMELINE_KINDS.filter((k) => next.includes(k)));
          }}
        >
          {KIND_LABEL[kind]}
        </button>
      ))}
    </div>
  );
}

const stageName = (pipeline: Pipeline | undefined, key: string | undefined): string =>
  key === undefined ? 'a stage' : (pipeline?.stages.find((s) => s.key === key)?.name ?? key);

const isSource = (value: string | undefined): value is SignalModule =>
  value !== undefined && value in SIGNAL_SOURCE;

/** A web, product, revenue, A/B or signal row (CC5 D4): the server's line and the source icon. */
function SignalItemRow({ item }: { item: TimelineItem }) {
  const prefix = item.kind.split('.', 1)[0];
  const source = [prefix, item.evidence?.module, item.source_module].find(isSource);
  const glyph = source === undefined ? Radio : SIGNAL_SOURCE[source].icon;
  return (
    <li
      data-kind={item.kind}
      className="flex items-start gap-2.5 border-b border-line py-2 text-[12.5px] last:border-b-0"
    >
      <Icon icon={glyph} size={14} className="mt-0.5 shrink-0 text-fg-3" />
      <div className="min-w-0 flex-1 font-medium">
        <SignalText signal={{ text: item.text ?? '', evidence: item.evidence ?? null }} />
      </div>
      <time
        dateTime={item.occurred_at}
        title={new Date(item.occurred_at).toUTCString()}
        className="shrink-0 text-xs whitespace-nowrap text-fg-3"
      >
        {fmtDate(item.occurred_at)}
      </time>
    </li>
  );
}

/**
 * An `email.sent` row (mockup `mlTimeline`): the tag and the bold subject, who sent it to whom
 * and when, and where it started. A redacted item says only who sent it and when.
 */
export function EmailRow({ item }: { item: TimelineItem }) {
  const email = describeEmail(item);
  // A campaign partner leads to a Campaigns screen: plain text while the plugin is not enabled (PL7).
  const campaigns = usePluginEnabled('campaigns');
  const when = fmtDate(item.occurred_at);
  return (
    <li
      data-kind={item.kind}
      className="flex items-start gap-2.5 border-b border-line py-2 text-[12.5px] last:border-b-0"
    >
      <Icon icon={GLYPH.email} size={14} className="mt-0.5 shrink-0 text-fg-3" />
      <div className="min-w-0 flex-1">
        {email.redacted ? (
          <span className="text-fg-3">{emailLine(email, when)}</span>
        ) : (
          <>
            <div>
              <span className="mr-1 rounded-[4px] bg-hover px-1.5 py-px font-mono text-2xs text-fg-2">
                email.sent
              </span>
              {email.subject ? <b className="font-medium">{email.subject}</b> : null}
            </div>
            <div className="text-fg-3">{emailLine(email, when)}</div>
            {email.source ? (
              <div className="text-fg-3">
                {email.source.text}
                {email.source.ref ? (
                  <>
                    {' '}
                    <NamedChip refId={email.source.ref} />
                  </>
                ) : email.source.href && campaigns ? (
                  <>
                    {' '}
                    <a href={email.source.href} className="text-fg hover:underline">
                      {email.source.label}
                    </a>
                  </>
                ) : email.source.label ? (
                  <> {email.source.label}</>
                ) : null}
              </div>
            ) : null}
          </>
        )}
      </div>
    </li>
  );
}

/** One row: the glyph, the sentence in words with stage and people names, a chip, the day. */
function Row({ item, pipeline }: { item: TimelineItem; pipeline: Pipeline | undefined }) {
  if (item.kind === 'email.sent') return <EmailRow item={item} />;
  if (item.text) return <SignalItemRow item={item} />;
  const d = describeItem(item);
  let sentence: ReactNode = d.label
    .replace('{from}', stageName(pipeline, d.stages?.from))
    .replace('{to}', stageName(pipeline, d.stages?.to))
    .replace('{stage}', stageName(pipeline, d.stages?.stage));
  if (d.who?.from !== undefined || d.who?.to !== undefined)
    sentence = (
      <>
        {d.label}
        {d.who.from ? (
          <>
            {' from '}
            <PersonName userId={d.who.from} className="font-medium" />
          </>
        ) : null}
        {d.who.to ? (
          <>
            {' to '}
            <PersonName userId={d.who.to} className="font-medium" />
          </>
        ) : null}
      </>
    );
  // The company's own items point at the company or deal itself: nothing to link on its page.
  const chip = d.who?.person ?? (d.glyph === 'crm' ? undefined : (item.subject_ref ?? undefined));
  // A task's title is the chip's; the other details (reason, summary, counts) stand under the row.
  const detail = d.detail && !(d.glyph === 'task' && chip) ? d.detail : undefined;
  return (
    <li
      data-kind={item.kind}
      className="flex items-start gap-2.5 border-b border-line py-2 text-[12.5px] last:border-b-0"
    >
      <Icon icon={GLYPH[d.glyph]} size={14} className="mt-0.5 shrink-0 text-fg-3" />
      <div className="min-w-0 flex-1">
        <span className="font-medium">{sentence}</span>
        {detail ? <span className="text-fg-3"> · {detail}</span> : null}
        {chip && /^[A-Z]+-\d+$/.test(chip) ? (
          <>
            {' '}
            <NamedChip refId={chip} />
          </>
        ) : null}
      </div>
      <time
        dateTime={item.occurred_at}
        title={new Date(item.occurred_at).toUTCString()}
        className="shrink-0 text-xs whitespace-nowrap text-fg-3"
      >
        {fmtDate(item.occurred_at)}
      </time>
    </li>
  );
}

/**
 * The Timeline of the company page (S4, ADR-0081): newest first, kind chips, "N items hidden" for
 * what the viewer may not read (it is only counted), "Private meeting" rows for meetings they
 * attended, and "Load more" by cursor.
 */
export function CompanyTimeline({
  company,
  pageSize = 20,
  className,
}: {
  company: string;
  pageSize?: number;
  className?: string;
}) {
  const [kinds, setKinds] = useState<TimelineKind[]>([]);
  const meetings = usePluginEnabled('meetings');
  const notes = usePluginEnabled('notes');
  const web = usePluginEnabled('web-analytics');
  const product = usePluginEnabled('product-analytics');
  const ab = usePluginEnabled('ab-tests');
  // A Meetings, Notes, Web, Product or A/B filter picked before its plugin went off is not sent nor shown.
  const sent = visibleKinds(kinds, { meetings, web, product, ab, notes });
  const pipeline = useQuery(pipelineQuery());
  const list = usePagedList(
    (cursor) =>
      timelineQuery(company, {
        kinds: sent,
        limit: pageSize,
        ...(cursor === undefined ? {} : { cursor }),
      }),
    `${company}|${sent.join(',')}`,
  );
  const hidden = list.pages[0]?.hidden_count ?? 0;
  const items = list.pages.flatMap((page) => page.items);
  return (
    <Dsec title="Timeline" className={cn(className)}>
      <KindChips kinds={sent} onChange={setKinds} />
      {list.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading the timeline…
        </p>
      ) : list.isError ? (
        <div role="alert" className="flex items-center gap-2 text-md text-bad-ink">
          The timeline could not be loaded.
          <Button
            size="sm"
            onClick={() => {
              void list.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : (
        <Fragment>
          {items.length === 0 ? (
            <p className="text-md text-fg-3">No activity yet.</p>
          ) : (
            <ol aria-label="Timeline items" className="flex flex-col">
              {items.map((item) => (
                <Row key={item.id} item={item} pipeline={pipeline.data} />
              ))}
            </ol>
          )}
          {hidden > 0 ? (
            <p className="text-sm text-fg-3" title="Items you may not read are only counted">
              {hidden} {hidden === 1 ? 'item' : 'items'} hidden
            </p>
          ) : null}
          {list.moreFailed ? (
            <p role="alert" className="text-sm text-bad-ink">
              More could not be loaded.
            </p>
          ) : null}
          {list.hasMore ? (
            <div>
              <Button size="sm" onClick={list.loadMore}>
                Load more
              </Button>
            </div>
          ) : list.loadingMore ? (
            <p role="status" className="text-sm text-fg-3">
              Loading more…
            </p>
          ) : null}
        </Fragment>
      )}
    </Dsec>
  );
}
