import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info, Send } from 'lucide-react';
import { useState } from 'react';
import { ComposeEmailDialog, hasDraft, useCurrentUser, usePluginEnabled } from '@/shell/sdk';
import { partnerQuery } from '../api';
import { formatDay } from '../model';
import {
  costText,
  daysUntil,
  expiryState,
  gaveSummary,
  gotSummary,
  partnerCompose,
  partnerReturnTo,
  reachText,
  trafficText,
} from '../partners-model';
import { PARTNER_STAGE_LABEL, type Campaign, type Partner, type PartnerEvent } from '../types';
import { eventText } from './partner-events';
import { todayIso } from './partner-failure';
import { Eyebrow, Kv, KvRow, LinkRow, Tag } from './partner-parts';
import { PartnerActions } from './PartnerActions';
import { PartnerFeedback } from './PartnerFeedback';

/** A review link is shown only when it is a path of this app or an http(s) address. */
const safeHref = (href: string): string | undefined =>
  /^\/(?!\/)/.test(href) || /^https?:\/\//i.test(href) ? href : undefined;

function ExpiryNote({ partner }: { partner: Partner }) {
  const today = todayIso();
  const state = expiryState(partner, today);
  const expires = partner.access?.expires_at ?? null;
  if ((state !== 'soon' && state !== 'expired') || expires === null) return null;
  const days = daysUntil(expires, today);
  return (
    <LinkRow warn>
      <Icon icon={Info} size={14} />
      <span className="min-w-0 flex-1">
        {state === 'expired'
          ? `The access expired on ${formatDay(expires)}.`
          : days === 0
            ? `The access expires today (${formatDay(expires)}).`
            : `The access expires in ${String(days)} ${days === 1 ? 'day' : 'days'} (${formatDay(expires)}).`}
      </span>
    </LinkRow>
  );
}

function ReviewBanner({ partner }: { partner: Partner }) {
  const proposal = partner.access_proposal;
  if (proposal === null) return null;
  const href = safeHref(proposal.review_url);
  return (
    <LinkRow warn>
      <Icon icon={Info} size={14} />
      <span className="min-w-0 flex-1">
        Trial access goes to review first: <b className="font-medium">{proposal.proposal_key}</b> is
        waiting in the Inbox. Nothing is sent until someone approves it.
      </span>
      {href ? (
        <a href={href} className="text-accent-ink hover:underline">
          Open review
        </a>
      ) : null}
    </LinkRow>
  );
}

function Timeline({
  events,
  partnerName,
}: {
  events: readonly PartnerEvent[];
  partnerName: string;
}) {
  return (
    <section aria-label="Partner timeline">
      <Eyebrow>Timeline</Eyebrow>
      {events.length === 0 ? (
        <p className="text-fg-3">No history yet.</p>
      ) : (
        <ol className="text-[12.5px]">
          {events.map((e) => (
            <li
              key={e.id}
              className="flex min-w-0 gap-2.5 border-t border-line py-1.5 first:border-t-0"
            >
              <span className="min-w-[48px] text-fg-3">{formatDay(e.at)}</span>
              <span className="min-w-0 flex-1">{eventText(e, partnerName)}</span>
              <span className="text-fg-3">
                {e.actor.name}
                {e.by_agent ? ' (agent)' : ''}
              </span>
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}

/**
 * The "Send email" button of a partner (mockup `mlComposePartner`) and its compose dialog. It is
 * not behind the campaign-edit gate: anyone who can read the campaign and is not a guest may send
 * from their own Gmail (the server decides who may read it). The Google sign-in returns to the
 * Partners tab with this partner selected, where a kept draft reopens the dialog.
 */
function SendEmail({ campaign, partner }: { campaign: Campaign; partner: Partner }) {
  const user = useCurrentUser();
  const mailOn = usePluginEnabled('mail');
  const returnTo = partnerReturnTo(window.location.pathname, partner.id);
  const [open, setOpen] = useState(() => hasDraft(returnTo));
  if (!mailOn || user.role === 'guest') return null;
  const prefill = partnerCompose(campaign, partner);
  return (
    <>
      <Button
        size="sm"
        variant="primary"
        onClick={() => {
          setOpen(true);
        }}
      >
        <Icon icon={Send} size={14} />
        Send email
      </Button>
      <ComposeEmailDialog
        open={open}
        onOpenChange={setOpen}
        to={prefill.to}
        srcLabel={prefill.srcLabel}
        ctx={prefill.ctx}
        subject={prefill.subject}
        sourceRef={{ kind: 'campaign_partner', ref: partner.id }}
        subjectRefs={[]}
        returnTo={returnTo}
      />
    </>
  );
}

/**
 * The panel of the selected partner (mockup `cpPartners`): header, key-value block, the review
 * banner, the timeline and the feedback. The events and feedback come from the detail read.
 */
export function PartnerDetail({
  campaign,
  partner,
  editable,
  onDeleted,
}: {
  campaign: Campaign;
  partner: Partner;
  editable: boolean;
  onDeleted: () => void;
}) {
  const detail = useQuery(partnerQuery(campaign.key, partner.id));
  const [problem, setProblem] = useState<string>();
  const leads = partner.link === null ? '' : ` · ${String(partner.leads)} leads`;
  return (
    <section
      aria-label={`Partner ${partner.person.name}`}
      className="min-w-0 rounded-lg border border-line bg-surface"
    >
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h3 className="text-[13px] font-semibold">{partner.person.name}</h3>
        <span className="text-fg-3">
          {partner.outlet}
          {partner.outlet_url === null ? null : (
            <>
              {' · '}
              <span className="font-mono">{partner.outlet_url}</span>
            </>
          )}
        </span>
        <span className="flex-1" />
        <SendEmail campaign={campaign} partner={partner} />
        {editable ? (
          <PartnerActions
            campaign={campaign}
            partner={partner}
            onProblem={setProblem}
            onDeleted={onDeleted}
          />
        ) : null}
      </div>
      <div className="flex flex-col gap-3 px-3.5 pb-3.5">
        {problem ? (
          <p role="alert" className="text-[12.5px] text-bad-ink">
            {problem}
          </p>
        ) : null}
        <Kv>
          <KvRow label="Stage">
            {PARTNER_STAGE_LABEL[partner.stage]}
            <span className="text-fg-3"> · since {formatDay(partner.stage_since)}</span>
          </KvRow>
          <KvRow label="What we gave">{gaveSummary(partner)}</KvRow>
          <KvRow label="What we got">{gotSummary(partner)}</KvRow>
          <KvRow label="Traffic">
            {trafficText(partner)}
            {leads}
          </KvRow>
          <KvRow label="Reach">{reachText(partner)}</KvRow>
          <KvRow label="Cost">{costText(partner.cost)}</KvRow>
          {partner.link === null ? null : (
            <KvRow label="Tracked link">
              <span className="font-mono text-[11.5px]">{partner.link.url}</span>
            </KvRow>
          )}
          <KvRow label="Deliverables">
            {partner.deliverables.length === 0 ? (
              '–'
            ) : (
              <span className="inline-flex flex-wrap gap-1.5">
                {partner.deliverables.map((d) => (
                  <Tag key={d.id}>{d.title}</Tag>
                ))}
              </span>
            )}
          </KvRow>
        </Kv>
        <ExpiryNote partner={partner} />
        <ReviewBanner partner={partner} />
        {detail.isPending ? (
          <p role="status" className="text-sm text-fg-3">
            Loading history and feedback…
          </p>
        ) : detail.isError ? (
          <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
            Could not load the history and feedback.
            <Button
              size="sm"
              onClick={() => {
                void detail.refetch();
              }}
            >
              Try again
            </Button>
          </div>
        ) : (
          <>
            <Timeline events={detail.data.events} partnerName={partner.person.name} />
            <PartnerFeedback
              campaign={campaign}
              partner={partner}
              feedback={detail.data.feedback}
              editable={editable}
            />
          </>
        )}
      </div>
    </section>
  );
}
