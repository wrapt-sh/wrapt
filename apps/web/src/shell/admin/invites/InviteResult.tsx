import type {
  CreateInviteResponse,
  CreateInviteResult,
  InviteOutcome,
} from '@wrapt/api-client/platform';
import {
  Button,
  DialogBody,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Pill,
} from '@wrapt/ui';
import { Copy } from 'lucide-react';
import { notify } from '@/data/notify';
import { copyText } from './copy';
import { BadPill } from './pills';

const OUTCOME_LABEL: Record<InviteOutcome, string> = {
  invited: 'Invited',
  already_a_user: 'Already a user',
  invite_pending: 'Invite pending',
  invalid_domain: 'Not in a Workspace domain',
  invalid_email: 'Invalid email',
};

/** The mockup's `OB_OUT`: Invited is `run`, Already a user `done`, Invite pending `idle`, the rest bad. */
function OutcomePill({ outcome }: { outcome: InviteOutcome }) {
  const label = OUTCOME_LABEL[outcome];
  switch (outcome) {
    case 'invited':
      return <Pill variant="run">{label}</Pill>;
    case 'already_a_user':
      return <Pill variant="done">{label}</Pill>;
    case 'invite_pending':
      return <Pill variant="idle">{label}</Pill>;
    case 'invalid_domain':
    case 'invalid_email':
      return <BadPill>{label}</BadPill>;
  }
}

const TTL = 'Each link works once, for 24 hours.';

/** The line under "n of m invited": emails on their way, or copy each link (the mockup's two). */
export function resultSubtitle(
  response: CreateInviteResponse,
  made: number,
  emailRequested: boolean,
): string {
  if (made === 0) return 'Nothing was created.';
  if (!emailRequested) return `Copy each link and send it yourself. ${TTL}`;
  if (!response.email_enabled)
    return `Email is not configured: copy each link and send it yourself. ${TTL}`;
  if (response.results.some((r) => r.email_status === 'failed'))
    return `The email could not be sent: copy each link and send it yourself. ${TTL}`;
  return `The emails are on their way. ${TTL}`;
}

function ResultRow({ result }: { result: CreateInviteResult }) {
  return (
    <div className="flex flex-col gap-2 rounded-[8px] border border-line px-3 py-2.5">
      <div className="flex items-center gap-2">
        <span className="min-w-0 overflow-hidden font-mono text-ellipsis">{result.email}</span>
        <span className="flex-1" />
        <OutcomePill outcome={result.outcome} />
      </div>
      {result.outcome === 'invited' && typeof result.link === 'string' && (
        <div className="flex flex-wrap items-center gap-2 rounded-[8px] border border-line bg-surface px-3 py-2.5">
          <code className="min-w-0 flex-1 overflow-x-auto font-mono text-[12px] whitespace-nowrap text-fg">
            {result.link}
          </code>
          <Button
            size="sm"
            onClick={() => {
              const link = result.link;
              if (typeof link !== 'string') return;
              void copyText(link).then((copied) => {
                notify({
                  title: copied ? 'Invite link copied' : "Couldn't copy the link",
                  ...(copied ? {} : { description: 'Select the link and copy it.' }),
                });
              });
            }}
          >
            <Icon icon={Copy} size={14} />
            Copy link
          </Button>
        </div>
      )}
    </div>
  );
}

/**
 * The second step of the Invite people dialog (mockup `MODALS.invite` with a result): a row per
 * address with its outcome and, for an invited one, the link and Copy link. The links live in the
 * dialog's state only.
 */
export function InviteResult({
  response,
  emailRequested,
  onDone,
}: {
  response: CreateInviteResponse;
  emailRequested: boolean;
  onDone: () => void;
}) {
  const made = response.results.filter((r) => r.outcome === 'invited').length;
  return (
    <>
      <DialogHeader>
        <DialogTitle>
          {made} of {response.results.length} invited
        </DialogTitle>
        <DialogDescription>{resultSubtitle(response, made, emailRequested)}</DialogDescription>
      </DialogHeader>
      <DialogBody className="gap-2.5">
        {response.results.map((result) => (
          <ResultRow key={result.email} result={result} />
        ))}
      </DialogBody>
      <DialogFooter>
        <Button variant="primary" onClick={onDone}>
          Done
        </Button>
      </DialogFooter>
    </>
  );
}
