import { Button, Icon } from '@wrapt/ui';
import { Copy } from 'lucide-react';
import { useState } from 'react';
import { appLocation } from '@/boot/location';
import { notify } from '@/data/notify';
import { WriteGate } from '@/shell/states/WriteGate';
import { formatDate } from '../format';
import type { MoveReconnect, MoveReconnectItem, MoveRunnerFollow } from './api';
import type { FlowContext } from './flow';
import { Chip, Mono, copyText } from './parts';
import { useReconnectDone, useReconnectTest } from './queries';
import { Fine, Note, Panel, Row } from './ui';

const isWebAddress = (url: string): boolean => /^https?:\/\//.test(url);

/** A webhook path with its endpoint token cut short on screen; Copy path copies it whole. */
const maskPath = (path: string): string => path.replace(/_[0-9A-Za-z]+$/, '_…');

function StateChip({ state }: { state: MoveReconnectItem['state'] }) {
  switch (state) {
    case 'done':
      return <Chip tone="good">Fixed</Chip>;
    case 'automatic':
      return <Chip>Automatic</Chip>;
    case 'not_configured_here':
      return <Chip tone="warn">Not set up here</Chip>;
    case 'needs_fix':
      return <Chip tone="warn">Needs a fix</Chip>;
  }
}

/** What to do for one item, in the words of its `fix`. */
function fixText(item: MoveReconnectItem): string {
  const where = item.new_url ?? '';
  switch (item.fix) {
    case 'test':
      return `Add ${where} as an authorised redirect address for ${item.name}, then test it here.`;
    case 'mark_fixed':
      return item.kind === 'webhook'
        ? `In ${item.name}, set the webhook address to your hooks address followed by the path below, then mark it fixed.`
        : `Add ${where} to ${item.holds}. Connected accounts keep working. Then mark it fixed.`;
    case 'settings':
      return `This server does not have these settings yet: the old computer kept them in its settings file, which does not move. Add the client ID and secret of ${item.name} to this server’s settings and restart Wrapt, then add ${where} to the app. Until then, connected accounts cannot refresh.`;
  }
}

function FixPanel({
  item,
  ctx,
  onClose,
}: {
  item: MoveReconnectItem;
  ctx: FlowContext;
  onClose: () => void;
}) {
  const done = useReconnectDone();
  const test = useReconnectTest();
  const path = item.webhook_path ?? null;
  return (
    <div className="flex flex-col gap-2">
      <Note>
        <span>{fixText(item)}</span>
        {path === null ? null : (
          <>
            {' '}
            <Mono>{maskPath(path)}</Mono>
          </>
        )}
      </Note>
      <div className="flex flex-wrap items-center gap-2">
        {path === null ? null : (
          <Button
            size="sm"
            onClick={() => {
              void copyText(path).then((copied) => {
                notify({ title: copied ? 'Path copied' : "Couldn't copy the path" });
              });
            }}
          >
            <Icon icon={Copy} size={13} />
            Copy path
          </Button>
        )}
        <WriteGate>
          {(disabled) =>
            item.fix === 'test' ? (
              <Button
                size="sm"
                variant="primary"
                disabled={disabled || test.isPending || ctx.busy}
                onClick={() => {
                  test.mutate(item.key, {
                    onSuccess: (result) => {
                      ctx.ok();
                      // The provider's own sign-in opens in this tab and returns to this page.
                      if (isWebAddress(result.authorize_url))
                        appLocation().assign(result.authorize_url);
                    },
                    onError: ctx.fail(`test ${item.name}`),
                  });
                }}
              >
                Test
              </Button>
            ) : (
              <Button
                size="sm"
                variant="primary"
                disabled={disabled || done.isPending || ctx.busy}
                onClick={() => {
                  done.mutate(item.key, {
                    onSuccess: () => {
                      ctx.ok();
                      notify({ title: 'Marked fixed' });
                      onClose();
                    },
                    onError: ctx.fail(`mark ${item.name} fixed`),
                  });
                }}
              >
                Mark fixed
              </Button>
            )
          }
        </WriteGate>
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>
    </div>
  );
}

function ItemRow({
  item,
  open,
  ctx,
  onToggle,
}: {
  item: MoveReconnectItem;
  open: boolean;
  ctx: FlowContext;
  onToggle: () => void;
}) {
  const fixable = item.state === 'needs_fix' || item.state === 'not_configured_here';
  const path = item.webhook_path ?? null;
  const oldUrl = item.old_url ?? '';
  const newUrl = item.new_url ?? '';
  return (
    <Row
      actions={
        <>
          <StateChip state={item.state} />
          {fixable ? (
            <Button
              size="sm"
              aria-expanded={open}
              aria-label={`Fix ${item.name}`}
              onClick={onToggle}
            >
              Fix
            </Button>
          ) : null}
        </>
      }
      below={
        <>
          {item.detail != null && item.detail !== '' ? (
            <Note tone="warn">{item.detail}</Note>
          ) : null}
          {open && fixable ? <FixPanel item={item} ctx={ctx} onClose={onToggle} /> : null}
        </>
      }
    >
      <b className="font-medium">{item.name}</b>
      <span className="text-fg-2">{item.holds}</span>
      {path !== null ? (
        <code className="font-mono text-xs text-fg-2 [overflow-wrap:anywhere]">
          {maskPath(path)}
        </code>
      ) : oldUrl !== '' || newUrl !== '' ? (
        <code className="font-mono text-xs text-fg-2 [overflow-wrap:anywhere]">
          {oldUrl} {'→'} {newUrl}
        </code>
      ) : null}
    </Row>
  );
}

const RUNNER_CHIP = {
  connected: <Chip tone="good">Connected</Chip>,
  waiting: <Chip tone="warn">Waiting for it to dial</Chip>,
  unreachable: <Chip tone="bad">This computer cannot reach it</Chip>,
  needs_relay: <Chip tone="bad">This computer cannot reach it</Chip>,
} as const;

/** The runner of the machine Wrapt runs on now (a paired machine that became its home). */
const isHere = (runner: MoveRunnerFollow): boolean =>
  runner.this_machine && runner.state === 'connected';

function runnerNote(runner: MoveRunnerFollow): string | null {
  if (isHere(runner)) return 'Wrapt runs on this machine now. Its runner keeps working';
  switch (runner.state) {
    case 'connected':
      return runner.direction === 'runner_dials' ? 'It dials this server now' : null;
    case 'waiting':
      return 'It learns the new address the next time the old computer reaches it';
    default:
      return 'Pair it again after the move; a relay comes later.';
  }
}

const KIND: Readonly<Partial<Record<string, string>>> = {
  runner_dials: 'Dials this server',
  wrapt_dials: 'This server dials it',
};

/**
 * After the move, on the new server (mockup `mvsArrived`): where Wrapt came from, the
 * registrations that still hold the old address with a Fix panel each, and the runners.
 */
export function Arrived({ reconnect, ctx }: { reconnect: MoveReconnect; ctx: FlowContext }) {
  const [open, setOpen] = useState<string | null>(null);
  const left = reconnect.items.filter(
    (i) => i.state === 'needs_fix' || i.state === 'not_configured_here',
  ).length;
  const origin = new URL(appLocation().href).origin;
  return (
    <>
      <Panel>
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="text-md font-medium [overflow-wrap:anywhere]">
              Moved here from {reconnect.moved_from}
              {reconnect.moved_at == null ? '' : ` on ${formatDate(reconnect.moved_at)}`}
            </span>
            <Fine>{origin}. The old computer keeps a copy for 30 days.</Fine>
          </div>
          <Chip tone="good">Running here</Chip>
        </div>
      </Panel>
      <Panel
        title="Reconnect"
        hint={
          left === 0
            ? 'Everything is reconnected'
            : `${String(left)} still ${left === 1 ? 'needs' : 'need'} a fix`
        }
      >
        <div>
          {reconnect.items.map((item) => (
            <ItemRow
              key={item.key}
              item={item}
              open={open === item.key}
              ctx={ctx}
              onToggle={() => {
                setOpen(open === item.key ? null : item.key);
              }}
            />
          ))}
        </div>
        <Fine>
          Each of these still holds the old address. People and runners work meanwhile; these
          registrations do not.
        </Fine>
      </Panel>
      {reconnect.runners.length === 0 ? null : (
        <Panel
          title="Runners"
          hint={`${String(reconnect.runners.length)} ${reconnect.runners.length === 1 ? 'runner' : 'runners'}`}
        >
          <div>
            {reconnect.runners.map((runner) => (
              <Row
                key={runner.name}
                actions={
                  isHere(runner) ? (
                    <Chip tone="good">This machine · Connected</Chip>
                  ) : (
                    RUNNER_CHIP[runner.state]
                  )
                }
              >
                <b className="font-mono font-medium">{runner.name}</b>
                {isHere(runner) ? (
                  <span className="text-fg-2">Paired machine</span>
                ) : KIND[runner.direction] === undefined ? null : (
                  <span className="text-fg-2">{KIND[runner.direction]}</span>
                )}
                {runnerNote(runner) === null ? null : (
                  <span className="text-[12.5px] text-fg-2">{runnerNote(runner)}</span>
                )}
              </Row>
            ))}
          </div>
        </Panel>
      )}
    </>
  );
}
