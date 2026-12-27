import type {
  FirstInviteChecklist as Checklist,
  FirstInviteItem,
  FirstInviteItemState,
} from '@wrapt/api-client/platform';
import {
  Button,
  DialogBody,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { PayerChoice } from '@/shell/first-invite/PayerChoice';
import { ITEM_ACTION, ITEM_SECTION, ITEM_TITLE } from '@/shell/first-invite/copy';
import { aiPayerQuery } from '@/shell/first-invite/queries';
import {
  payerBody,
  payerProblem,
  usePayerForm,
  useRecordedAcceptance,
  useSaveAiPayer,
} from '@/shell/first-invite/use-ai-payer';
import { BadPill, WarnPill } from './pills';

/** The mockup's `pill` map: Done is `run`, Needs attention `reauth`, Blocked `ob-bad`, Optional `idle`. */
function StatePill({ state }: { state: FirstInviteItemState }) {
  switch (state) {
    case 'green':
      return <Pill variant="run">Done</Pill>;
    case 'attention':
      return <WarnPill>Needs attention</WarnPill>;
    case 'blocked':
      return <BadPill>Blocked</BadPill>;
    case 'off':
      return <Pill variant="idle">Optional</Pill>;
  }
}

function Num({ n, state }: { n: number; state: FirstInviteItemState }) {
  const tone =
    state === 'green'
      ? 'border-good bg-good text-white'
      : state === 'blocked'
        ? 'border-bad bg-bad text-white'
        : 'border-line-2 text-fg-2';
  return (
    <span
      aria-hidden="true"
      className={`inline-grid size-[22px] flex-none place-items-center rounded-full border text-[11.5px] font-semibold ${tone}`}
    >
      {n}
    </span>
  );
}

/** The payer choice opened inside its row (mockup `fi-toggle`): the shared choice and Save choice. */
function PayerInline({ onSaved }: { onSaved: () => void }) {
  const payer = useQuery(aiPayerQuery());
  const form = usePayerForm(payer.data);
  const write = useSaveAiPayer();
  const view = payer.data;
  const recorded = useRecordedAcceptance(view);
  if (!view) {
    return (
      <p className="ml-[30px] text-[12.5px] text-fg-3">
        {payer.isError ? 'Could not load who pays.' : 'Loading…'}
      </p>
    );
  }
  const refused = payerProblem(view, form.value, form.accepted, recorded);
  return (
    <div className="flex flex-col gap-2">
      <PayerChoice
        view={view}
        value={form.value}
        onValueChange={(next) => {
          form.pick(next);
          write.reset();
        }}
        accepted={form.accepted}
        onAcceptedChange={form.accept}
        recorded={recorded}
      />
      {write.stepUp}
      {write.error ? (
        <p role="alert" className="pl-[30px] text-[12.5px] text-bad-ink">
          {write.error}
        </p>
      ) : null}
      <div className="pl-[30px]">
        <Button
          type="button"
          size="sm"
          variant="primary"
          disabled={refused !== null || write.pending}
          onClick={() => {
            if (form.value === null) return;
            write.save(payerBody(form.value, form.accepted, recorded), onSaved);
          }}
        >
          Save choice
        </Button>
      </div>
    </div>
  );
}

function Row({
  item,
  index,
  open,
  onToggle,
  onGo,
  onMove,
  onCreateAccount,
}: {
  item: FirstInviteItem;
  index: number;
  open: boolean;
  onToggle: () => void;
  onGo: (section: string) => void;
  onMove: () => void;
  onCreateAccount: () => void;
}) {
  const title = ITEM_TITLE[item.id];
  const section = ITEM_SECTION[item.id];
  const fixable = item.state !== 'green';
  let action: ReactNode = null;
  if (item.id === 'ai') {
    action = (
      <Button type="button" variant="ghost" size="sm" className="-ml-2" onClick={onToggle}>
        {open ? 'Close' : item.state === 'green' ? 'Change' : 'Choose'}
      </Button>
    );
  } else if (item.id === 'account' && fixable) {
    action = (
      <Button type="button" variant="ghost" size="sm" className="-ml-2" onClick={onCreateAccount}>
        Create your account
      </Button>
    );
  } else if (item.id === 'address' && item.link) {
    // ADR-0130 section 12, mockup `fi-move`: the row opens Settings, Move Wrapt.
    action = (
      <>
        {item.link.disabled ? (
          <span className="text-fg-3">Move Wrapt (disabled)</span>
        ) : (
          <Button type="button" variant="ghost" size="sm" className="-ml-2" onClick={onMove}>
            Move Wrapt
          </Button>
        )}
        {item.link.note ? <span className="text-[12px] text-fg-3">{item.link.note}</span> : null}
      </>
    );
  } else if (section !== undefined && fixable) {
    action = (
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="-ml-2"
        onClick={() => {
          onGo(section);
        }}
      >
        {ITEM_ACTION[item.id] ?? title}
      </Button>
    );
  }
  return (
    <li
      data-item={item.id}
      data-state={item.state}
      className={
        item.state === 'blocked'
          ? 'flex flex-col gap-1.5 rounded-lg border border-[color-mix(in_oklab,var(--bad)_35%,var(--line))] px-3 py-2.5'
          : 'flex flex-col gap-1.5 rounded-lg border border-line px-3 py-2.5'
      }
    >
      <div className="flex items-center gap-2">
        <Num n={index + 1} state={item.state} />
        <span className="font-medium">{title}</span>
        <span className="ml-2 inline-flex">
          <StatePill state={item.state} />
        </span>
      </div>
      <div className="pl-[30px] text-[12.5px] text-fg-3">{item.detail}</div>
      {action ? (
        <div className="flex flex-col items-start gap-0.5 pl-[30px] text-[12.5px]">{action}</div>
      ) : null}
      {item.id === 'runners' && item.runners && item.runners.length > 0 ? (
        <ul className="m-0 flex list-disc flex-col gap-1 pr-0 pl-12 text-[12.5px]">
          {item.runners.map((runner) => (
            <li key={runner.name}>
              <span className="font-mono">{runner.name}</span>{' '}
              <span className="text-fg-3">{runner.kind_label}</span>: {runner.effect}.
            </li>
          ))}
        </ul>
      ) : null}
      {item.id === 'ai' && open ? <PayerInline onSaved={onToggle} /> : null}
    </li>
  );
}

/**
 * The first-invite checklist (mockup `fiChecklist`, ADR-0125 section 7): the Invite people dialog
 * opens as this while the instance's first invite is still ahead. Continue stays off until the
 * server says every required item is done. Fixing an item goes to its Admin section, and the
 * address to Settings, Move Wrapt; who pays is chosen right in its row.
 */
export function FirstInviteChecklist({
  checklist,
  onContinue,
  onCancel,
  onGo,
  onMove,
  onCreateAccount,
}: {
  checklist: Checklist;
  onContinue: () => void;
  onCancel: () => void;
  onGo: (section: string) => void;
  onMove: () => void;
  onCreateAccount: () => void;
}) {
  const [payerOpen, setPayerOpen] = useState(false);
  const required = checklist.items.filter((i) => i.required);
  const left = required.filter((i) => i.state !== 'green').length;
  return (
    <div data-testid="first-invite-checklist">
      <DialogHeader>
        <DialogTitle>Before you invite anyone</DialogTitle>
        <DialogDescription>
          {checklist.ready
            ? 'Everything required is done.'
            : `${String(left)} of ${String(required.length)} required ${left === 1 ? 'item needs' : 'items need'} attention.`}{' '}
          Mail is optional.
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <ol className="m-0 flex list-none flex-col gap-2 p-0">
          {checklist.items.map((item, index) => (
            <Row
              key={item.id}
              item={item}
              index={index}
              open={item.id === 'ai' && payerOpen}
              onToggle={() => {
                setPayerOpen(!payerOpen);
              }}
              onGo={onGo}
              onMove={onMove}
              onCreateAccount={onCreateAccount}
            />
          ))}
        </ol>
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          type="button"
          variant="primary"
          disabled={!checklist.ready}
          aria-disabled={!checklist.ready}
          onClick={onContinue}
        >
          Send invites
        </Button>
      </DialogFooter>
    </div>
  );
}
