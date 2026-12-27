import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Icon,
  Pill,
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useRef, useState, type MouseEvent } from 'react';
import { EntityLink, useModuleEnabled, usePluginEnabled } from '@/shell/sdk';
import { acknowledgeSignal, followUpSignal } from '../api';
import { addDays, todayIso } from '../format';
import type { Evidence, Signal } from '../types';
import { NamedChip } from './NamedChip';
import { SIGNAL_SOURCE as SOURCE } from './signal-source';

const PRESETS: readonly { label: string; days: number }[] = [
  { label: 'Tomorrow', days: 1 },
  { label: 'In 3 days', days: 3 },
  { label: 'Next week', days: 7 },
];

const NO_OPEN_DEAL = 'No open deal to follow up on.';

const FOCUS =
  'outline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-accent';

/** Whether an application path (with its search) is a route of this app, not the not-found page. */
function resolves(router: ReturnType<typeof useRouter>, target: string): boolean {
  const { pathname } = new URL(target, 'http://app.example');
  const [, params, found] = router.getMatchedRoutes(pathname);
  // A match through the splat (`**`) is the not-found case, as the router itself treats it.
  return found !== undefined && params['**'] === undefined;
}

/**
 * The text of a signal. With evidence whose module is enabled in this app, it opens
 * the provider's screen: an application path (when it is a route of the app) by the router, an
 * entity ref through `/r/`.
 * Otherwise it is plain text. The company chip beside it is a separate link.
 */
export function SignalText({ signal }: { signal: Pick<Signal, 'text' | 'evidence'> }) {
  const router = useRouter();
  const evidence: Evidence | null | undefined = signal.evidence;
  const moduleEnabled = useModuleEnabled(evidence?.module ?? 'web');
  const revenuePlugin = usePluginEnabled('revenue');
  // A Web evidence link goes to a screen of the `web-analytics` plugin, and a revenue signal to a
  // Revenue screen: either plugin may be off (PL7).
  const webEnabled = usePluginEnabled('web-analytics');
  // The same for a Product evidence link and the `product-analytics` plugin.
  const productEnabled = usePluginEnabled('product-analytics');
  const enabled =
    moduleEnabled &&
    (evidence?.module !== 'web' || webEnabled) &&
    (evidence?.module !== 'product' || productEnabled) &&
    (evidence?.module !== 'revenue' || revenuePlugin);
  const classes = 'min-w-50 flex-1';
  if (!evidence || !enabled) return <span className={classes}>{signal.text}</span>;
  const { target, label } = evidence;
  if (target.startsWith('/') && !target.startsWith('//')) {
    if (!resolves(router, target)) return <span className={classes}>{signal.text}</span>;
    return (
      <span className={classes}>
        <a
          href={target}
          title={label}
          className={`text-fg ${FOCUS}`}
          onClick={(event: MouseEvent<HTMLAnchorElement>) => {
            if (event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey) return;
            event.preventDefault();
            void router.navigate({ href: target } as never);
          }}
        >
          {signal.text}
        </a>
      </span>
    );
  }
  return (
    <span className={classes}>
      <EntityLink refId={target} title={label} className={`text-fg ${FOCUS}`}>
        {signal.text}
      </EntityLink>
    </span>
  );
}

/** Follow-up: a due-date popover (the next-action date pattern), then the next action is set. */
function FollowUp({ signal }: { signal: Signal }) {
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState('');
  const requestId = useRef(newIdempotencyKey());
  const noDeal = signal.company.stage == null;
  const send = useMutation({
    mutationFn: (due: string) =>
      followUpSignal(signal.id, signal.company.key, {
        kind: 'follow_up',
        due,
        request_id: requestId.current,
      }),
    onSuccess: (outcome) => {
      if (!outcome.ok) return;
      requestId.current = newIdempotencyKey();
      setOpen(false);
      setPicked('');
    },
  });
  const refused = send.data?.ok === false;

  if (noDeal) {
    return (
      <Tooltip>
        <TooltipTrigger
          render={
            <Button
              size="sm"
              variant="ghost"
              aria-disabled="true"
              className="cursor-not-allowed opacity-50"
              onClick={(event) => {
                event.preventDefault();
              }}
            />
          }
        >
          Follow-up
        </TooltipTrigger>
        <TooltipContent>{NO_OPEN_DEAL}</TooltipContent>
      </Tooltip>
    );
  }
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) send.reset();
      }}
    >
      <PopoverTrigger render={<Button size="sm" variant="ghost" />}>Follow-up</PopoverTrigger>
      <PopoverContent className="w-auto">
        <PopoverTitle>Follow-up due</PopoverTitle>
        <div className="flex flex-wrap items-center gap-1.5">
          {PRESETS.map(({ label, days }) => (
            <Button
              key={label}
              size="sm"
              disabled={send.isPending}
              onClick={() => {
                send.mutate(addDays(todayIso(), days));
              }}
            >
              {label}
            </Button>
          ))}
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <input
            type="date"
            aria-label="Pick a date"
            value={picked}
            min={todayIso()}
            onChange={(event) => {
              setPicked(event.target.value);
            }}
            className="h-control rounded-sm border border-line-control bg-surface px-2 text-md text-fg"
          />
          <Button
            size="sm"
            variant="primary"
            disabled={picked === '' || send.isPending}
            onClick={() => {
              send.mutate(picked);
            }}
          >
            Set date
          </Button>
        </div>
        {refused ? (
          <p role="alert" className="text-sm text-bad-ink">
            {NO_OPEN_DEAL}
          </p>
        ) : send.error ? (
          <p role="alert" className="text-sm text-bad-ink">
            {toApiError(send.error).message || 'Could not set the follow-up.'}
          </p>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

/**
 * One row of the Signals panel (mockup `vCrm`, signals tab): the source icon, the tag, the
 * company chip, the text, the faint stage and the "New" pill. Acknowledge and Follow-up show on
 * hover and while focus is inside the row (CRM-FR-30, an intentional difference from the mockup).
 */
export function SignalRow({ signal, stage }: { signal: Signal; stage: string | undefined }) {
  const { icon, label } = SOURCE[signal.source];
  const isNew = signal.acknowledged_at == null;
  const ack = useMutation({
    mutationFn: () => acknowledgeSignal(signal.id, signal.company.key),
  });
  return (
    <li className="group/row flex min-w-0 flex-wrap items-center gap-2.5 border-t border-line py-2 first:border-t-0">
      <Icon icon={icon} className="flex-none" data-testid={`signal-icon-${signal.source}`} />
      <span className="tag inline-flex h-[19px] items-center rounded-[5px] bg-sunken px-2 text-[11px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
        {label}
      </span>
      <NamedChip refId={signal.company.key} title={signal.company.name} />
      <SignalText signal={signal} />
      <span className="text-xs text-fg-3">{stage ?? ''}</span>
      {isNew ? <Pill variant="accent">New</Pill> : null}
      <div className="ml-auto flex items-center gap-1 opacity-0 transition-opacity group-focus-within/row:opacity-100 group-hover/row:opacity-100 pointer-coarse:opacity-100">
        {isNew ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={ack.isPending}
            onClick={() => {
              ack.mutate();
            }}
          >
            Acknowledge
          </Button>
        ) : null}
        <FollowUp signal={signal} />
      </div>
      {ack.isError ? (
        <p role="alert" className="basis-full text-sm text-bad-ink">
          The signal could not be acknowledged. {toApiError(ack.error).message}
        </p>
      ) : null}
    </li>
  );
}
