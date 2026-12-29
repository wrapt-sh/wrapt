import { Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { RefreshCw } from 'lucide-react';
import { Suspense, useRef, type ReactNode } from 'react';
import {
  ActivityStream,
  Backlinks,
  DirectoryMerges,
  usePluginEnabled,
  type PeekTitleProps,
} from '@/shell/sdk';
import { invalidateCrm, useCompanyPatch } from '../api';
import { fmtDate, fmtDay } from '../format';
import { isDealRef, useCompanyDrawer } from '../hooks/useCompanyDrawer';
import { useFocusIntent } from '../hooks/useFocusIntent';
import type { Company, Deal, DealSummary, Pipeline } from '../types';
import { CompanyMeetings } from './CompanyMeetings';
import { CompanyProfile } from './CompanyProfile';
import { CompanyPropertiesSidebar } from './CompanyPropertiesSidebar';
import { CompanyRevenue } from './CompanyRevenue';
import { CompanySignals } from './CompanySignals';
import { CompanyTitle } from './CompanyTitle';
import { Contacts } from './Contacts';
import { ClosedDealNotice, DealList, TransitionNotice } from './DealState';
import { DealValue } from './DealValue';
import { Dsec } from './Dsec';
import { NamedChip } from './NamedChip';
import { loopOf } from './ProvenanceMarker';

interface Sections {
  company: Company;
  summary: DealSummary | undefined;
  deal: Deal | undefined;
  pipeline: Pipeline | undefined;
  toReview: number;
}

/**
 * The head: the name, edited in place (a rename goes through the company patch), and under it the
 * website in mono and "<stage> since <day>". The source moved to the Properties.
 */
export function CompanyHead({
  company,
  deal,
  summary,
  pipeline,
  titleProps,
  large = false,
}: Pick<Sections, 'company' | 'deal' | 'summary' | 'pipeline'> & {
  titleProps?: PeekTitleProps;
  /** The full page's large title; the peek keeps the compact size. */
  large?: boolean;
}) {
  const patch = useCompanyPatch(company.key);
  const current = deal ?? summary;
  const stage = current
    ? (pipeline?.stages.find((s) => s.key === current.stage)?.name ?? current.stage)
    : undefined;
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <CompanyTitle
        name={company.name}
        large={large}
        disabled={patch.writeState.disabled}
        {...(titleProps ? { titleProps } : {})}
        onSave={(name) => {
          patch.mutate({ name });
        }}
      />
      <div className="text-md text-fg-3">
        {company.website ? (
          <>
            <span className="font-mono">{company.website}</span>
            {stage && current ? ' · ' : null}
          </>
        ) : null}
        {stage && current ? `${stage} since ${fmtDay(current.stage_entered_at)}` : null}
      </div>
    </div>
  );
}

/**
 * "Profile filled in by <loop> on <day>" with "N to review" (CRM-FR-11): shown when a loop wrote
 * any field of the company; the review link also shows for pending proposals alone. N is the pending proposals that target it, and links to the queue.
 */
export function EnrichmentLine({ company, toReview }: Pick<Sections, 'company' | 'toReview'>) {
  const written = Object.values(company.fields)
    .map((f) => f.source)
    .filter((s) => s?.kind === 'loop')
    .sort((a, b) => (a && b ? b.applied_at.localeCompare(a.applied_at) : 0));
  const latest = written[0];
  if (!latest && toReview <= 0) return null;
  const loop = latest ? loopOf(latest) : undefined;
  return (
    <div className="flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]">
      <Icon icon={RefreshCw} size={12} className="text-fg-3" />
      <span className="min-w-0 flex-1">
        {latest ? (
          <>
            Profile filled in by {loop ? <NamedChip refId={loop} /> : 'a loop'} on{' '}
            {fmtDate(latest.applied_at)}
          </>
        ) : (
          'Proposed changes to review'
        )}
      </span>
      {toReview > 0 ? (
        <Link
          to="/inbox/$tab"
          params={{ tab: 'review' }}
          search={{ target: company.key }}
          className="inline-flex h-5 items-center rounded-sm bg-accent-soft px-2 text-xs font-medium text-accent-ink hover:underline"
        >
          {toReview} to review
        </Link>
      ) : null}
    </div>
  );
}

/** Shows "None" while the links under it have not produced a chip (CSS, so it follows Backlinks). */
const NONE_WHEN_EMPTY =
  '[&>section]:mt-0 [&>section]:border-0 [&>section]:pt-0 [&>section>h2]:sr-only [&:not(:has(li,[role=status],[role=alert]))]:before:text-md [&:not(:has(li,[role=status],[role=alert]))]:before:text-fg-3 [&:not(:has(li,[role=status],[role=alert]))]:before:content-["None"] [&_p:empty]:hidden [&>section]:gap-0';

/** Tasks and notes linked to the company and to its deal, with New note and Attach a page. */
export function TasksAndNotes({ company, deal }: { company: string; deal: string | undefined }) {
  // New note and Attach a page are Notes' screens: no link while Notes is not enabled (PL7 Notes).
  const notes = usePluginEnabled('notes');
  const action =
    'text-sm text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent';
  return (
    <Dsec title="Tasks and notes">
      <div className={`flex flex-wrap gap-1.5 ${NONE_WHEN_EMPTY}`}>
        <Suspense fallback={<span className="text-fg-3">Loading links…</span>}>
          <Backlinks subject={company} title="Links of the company" emptyText="" variant="flat" />
          {deal ? (
            <Backlinks subject={deal} title="Links of the deal" emptyText="" variant="flat" />
          ) : null}
        </Suspense>
      </div>
      {notes ? (
        <div className="flex gap-3">
          <Link to="/notes" search={{ new: true, attach: company }} className={action}>
            New note
          </Link>
          <Link to="/notes" search={{ attach: company }} className={action}>
            Attach a page
          </Link>
        </div>
      ) : null}
    </Dsec>
  );
}

/** Comments and the activity of the company (the SDK stream, as the Tasks drawer uses it). */
export function CompanyActivity({ company }: { company: string }) {
  const scope = useRef<HTMLDivElement>(null);
  // `c` on the board: the composer, idle (a button that opens the editor) or open, takes the focus.
  useFocusIntent(
    'comment',
    scope,
    '[contenteditable="true"], textarea:not([readonly]), button[aria-labelledby*="-label "]',
  );
  return (
    <div
      ref={scope}
      className={`[&>section]:mt-0 [&>section]:border-0 [&>section]:pt-0 [&>section>h2]:mb-2 [&>section>h2]:text-2xs [&>section>h2]:font-medium [&>section>h2]:tracking-eyebrow [&>section>h2]:text-fg-3 [&>section>h2]:uppercase`}
    >
      <Suspense
        fallback={
          <p role="status" className="text-fg-3">
            Loading comments…
          </p>
        }
      >
        <ActivityStream subject={company} />
      </Suspense>
    </div>
  );
}

/** The sections of a company in the order of the mockup's `drawerCompany`. */
export function CompanySections({
  company,
  deal,
  summary,
  pipeline,
  toReview,
}: Sections): ReactNode {
  return (
    <>
      <ClosedDealNotice company={company} summary={summary} deal={deal} pipeline={pipeline} />
      <TransitionNotice />
      <CompanyRevenue company={company.key} />
      <EnrichmentLine company={company} toReview={toReview} />
      <CompanySignals company={company.key} />
      <DealValue deal={deal} pipeline={pipeline} />
      <CompanyProfile company={company} deal={deal} />
      <Contacts contacts={company.contacts} company={{ key: company.key, name: company.name }} />
      <CompanyMeetings company={company.key} />
      <TasksAndNotes company={company.key} deal={summary?.key} />
      <DirectoryMerges refId={company.key} kind="company" onChanged={invalidateCrm} />
      <CompanyActivity company={company.key} />
    </>
  );
}

/**
 * P3, the company drawer (S3, mockup `drawerCompany`): the Peek of `C-n` and of `D-n`. `?peek=D-n`
 * shows the same company with that deal selected, so a closed card opens with its
 * outcome and Reopen. The shell's header carries the ref and the actions (`CompanyPeekHeader`);
 * the body is one column: the head, the Properties as a two-column grid, then the sections.
 * `titleProps` make the name the dialog's title.
 */
export function CompanyDrawer({
  refId,
  titleProps,
}: {
  refId: string;
  titleProps?: PeekTitleProps;
}) {
  const data = useCompanyDrawer(refId);
  if (data.isError)
    return (
      <p role="alert" className="text-md">
        Could not load this company.
      </p>
    );
  if (data.company === undefined) return <p role="status">Loading…</p>;
  const { company, summary, deal, pipeline, toReview } = data;
  return (
    <div className="flex flex-col gap-5" data-deal={isDealRef(refId) ? refId : undefined}>
      <CompanyHead
        company={company}
        summary={summary}
        deal={deal}
        pipeline={pipeline}
        {...(titleProps ? { titleProps } : {})}
      />
      <CompanyPropertiesSidebar
        compact
        company={company}
        summary={summary}
        deal={deal}
        pipeline={pipeline}
        shortcuts={{ scope: 'overlay:peek', idPrefix: 'crm.company-peek' }}
      />
      {summary ? <DealList deals={company.deals} selected={summary.key} /> : null}
      <CompanySections
        company={company}
        summary={summary}
        deal={deal}
        pipeline={pipeline}
        toReview={toReview}
      />
    </div>
  );
}
