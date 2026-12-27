import { Button, Icon, Pill, type PillVariant } from '@wrapt/ui';
import { useInfiniteQuery } from '@tanstack/react-query';
import { Send } from 'lucide-react';
import { useId } from 'react';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useCurrentProject } from '@/shell/projects/selectors';
import { useMailServices } from './services';
import { relativeTime } from '@/shell/integrations/format';
import { MAIL_COPY } from './copy';
import { sentQuery } from './api';
import type { MailSourceKind, SendRequest, SendStatus } from './types';

const STATUS: Record<SendStatus, { label: string; variant: PillVariant }> = {
  sent: { label: 'Sent', variant: 'ship' },
  sending: { label: 'Sending', variant: 'idle' },
  failed: { label: 'Failed', variant: 'rec' },
};

/** The mockup's "to X, cc Y" (`mlSentPanel`): addresses, no body. */
export function recipientsText(send: Pick<SendRequest, 'to' | 'cc'>): string {
  const to = `to ${send.to.join(', ')}`;
  return send.cc.length > 0 ? `${to}, cc ${send.cc.join(', ')}` : to;
}

/**
 * "Sent by you" (MAIL-FR-32): the signed-in person's own sends on a CRM person or company or a
 * partner, newest first: the subject, who it went to, its status and when. Never the body.
 * Renders nothing when there is nothing to show. Mockup `mlSentPanel` (`.dsec`, `.linkrow`).
 */
export function SentPanel({
  sourceKind,
  sourceRef,
  className,
}: {
  /** The kind of source the sends were made from: `crm_person`, `crm_company` or `campaign_partner`. */
  sourceKind?: MailSourceKind;
  /** The source's key, for example `P-12` or `C-4`. */
  sourceRef?: string;
  className?: string;
}) {
  const { api } = useMailServices();
  const headingId = useId();
  // Mail off: no request to /api/v1/outreach and no panel.
  const mailOn = usePluginEnabled('mail');
  const project = useCurrentProject()?.slug;
  const sends = useInfiniteQuery({
    ...sentQuery(api, {
      ...(sourceKind === undefined ? {} : { sourceKind }),
      ...(sourceRef === undefined ? {} : { sourceRef }),
      ...(project === undefined ? {} : { project }),
    }),
    enabled: mailOn,
  });
  const rows = sends.data?.pages.flatMap((page) => page.items) ?? [];
  if (!mailOn || rows.length === 0) return null;
  const now = new Date();
  return (
    <section
      aria-labelledby={headingId}
      data-slot="sent-panel"
      className={`flex flex-col gap-2 ${className ?? ''}`.trim()}
    >
      <h3
        id={headingId}
        className="mb-px text-2xs font-medium tracking-eyebrow text-fg-3 uppercase"
      >
        {MAIL_COPY.sentPanel}
      </h3>
      <ul className="m-0 flex list-none flex-col gap-2 p-0">
        {rows.map((send) => {
          const status = STATUS[send.status];
          return (
            <li
              key={send.id}
              className="flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-line px-2.5 py-1.75 text-[12.5px]"
            >
              <Icon icon={Send} size={14} className="shrink-0 text-fg-3" />
              <span className="min-w-0 flex-1">
                <b className="font-medium">{send.subject}</b>{' '}
                <span className="text-fg-3">{recipientsText(send)}</span>
              </span>
              <Pill variant={status.variant}>{status.label}</Pill>
              <span className="text-xs text-fg-3">
                {relativeTime(send.sent_at ?? send.created_at, now)}
              </span>
            </li>
          );
        })}
      </ul>
      {sends.hasNextPage ? (
        <Button
          type="button"
          size="sm"
          className="self-start"
          disabled={sends.isFetchingNextPage}
          onClick={() => {
            void sends.fetchNextPage();
          }}
        >
          Load more
        </Button>
      ) : null}
    </section>
  );
}
