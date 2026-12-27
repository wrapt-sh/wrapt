import type {
  DestroyMode,
  ProfileWork,
  RemainingWork,
  RunnerServer,
  ServerDestroyCheck,
} from '@wrapt/api-client/platform';
import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Database, Info, Lock } from 'lucide-react';
import { useId, useState, type SyntheticEvent } from 'react';
import { notify, useCurrentUser } from '@/shell/sdk';
import { problemReason } from '../errors';
import { Field } from './DialogParts';
import { invalidateRunnerServers } from './invalidation';
import { serverDestroyCheckQuery } from './queries';
import { destroyRunnerServer, purgeRunnerServer } from './requests';
import { costShort } from './burst-format';
import { serverRefusal } from './runner-copy';
import { Mono, Note } from './RunnerParts';
import {
  ProviderLink,
  firewallName,
  providerLink,
  providerName,
  serverSubtitle,
} from './ServerSection';
import { SERVER_POLL_MS, useServerPoll, useServerWrite } from './use-servers';

/*
 * Destroy server (OV4d; mockup `MODALS.cloudestroy`, plan D7): what is still on the server, per
 * runner; Purge kept work and its progress; and, once nothing remains, the confirmation (the
 * server's name, for a server Wrapt deletes at DigitalOcean) or the box that says the person will
 * delete it themselves (AWS, another person's DigitalOcean account, a refused account).
 */

/** The reasons that turn the dialog into the manual form. */
const ACCOUNT_REASONS: readonly string[] = [
  'cloud_connection_not_yours',
  'cloud_connection_missing',
  'cloud_reauth_needed',
];
const RECONNECT =
  'Reconnect DigitalOcean, or delete it in DigitalOcean and choose ‘I will delete it myself’.';

const reasonOf = (error: unknown): string => problemReason(error) ?? toApiError(error).code ?? '';

/** What a piece of work stores on the server: workspaces and snapshots (a machine is not kept). */
const stored = (work: RemainingWork): number =>
  work.holds.filter((h) => h === 'workspace' || h === 'snapshot').length;

const plural = (n: number, one: string, many: string): string => (n === 1 ? one : many);

/** How much work is being purged: its workspaces and snapshots, and the hidden threads' too. */
function purgingOf(check: ServerDestroyCheck | undefined): number {
  return (check?.profiles ?? []).reduce(
    (n, p) =>
      n +
      p.remaining
        .filter((r) => r.kind === 'purging')
        .reduce((m, r) => m + Math.max(stored(r), 1), 0) +
      p.hidden.filter((h) => h.kind === 'purging').reduce((m, h) => m + h.count, 0),
    0,
  );
}

const LINE = 'flex items-start gap-2 text-[12.5px] text-fg-2';

/** One runner of the server and what it still holds (mockup `remains`). */
function RunnerWork({ work }: { work: ProfileWork }) {
  const active = work.remaining.filter((r) => r.kind === 'active');
  const kept = work.remaining.filter((r) => r.kind === 'kept');
  const going = work.remaining.filter((r) => r.kind === 'purging');
  const held = work.remaining.filter((r) => r.kind === 'held');
  const keptCount = kept.reduce((n, r) => n + stored(r), 0);
  const goingCount = going.reduce((n, r) => n + stored(r), 0);
  const empty = work.remaining.length === 0 && work.hidden.length === 0;
  return (
    <div className="flex flex-col gap-1.5 rounded-[7px] border border-line px-3 py-2.25">
      <div className="font-mono text-xs font-medium">{work.name}</div>
      {work.hidden.map((h) => (
        <div key={h.kind} className={LINE}>
          <Icon icon={Lock} size={14} className="mt-px shrink-0 text-fg-3" />
          <span>{`${String(h.count)} ${plural(h.count, 'thread you cannot open still holds', 'threads you cannot open still hold')} work here.`}</span>
        </div>
      ))}
      {active.length > 0 ? (
        <ul className="m-0 flex list-disc flex-col gap-1 pl-4.5 text-[12.5px]">
          {active.map((r) => (
            <li key={r.thread}>
              <span className="font-mono text-xs">{r.thread}</span> {r.title}{' '}
              <span className="text-fg-2">
                {`· ${r.owner ? `${r.owner} · ` : ''}${r.holds.includes('machine') ? 'running' : 'paused'}`}
              </span>{' '}
              <Pill variant="idle" className="text-warn-ink">
                End it first
              </Pill>
            </li>
          ))}
        </ul>
      ) : null}
      {keptCount > 0 ? (
        <div className={LINE}>
          <Icon icon={Database} size={14} className="mt-px shrink-0 text-fg-3" />
          <span>{`Kept work of ended threads: ${String(keptCount)} (workspaces and snapshots). Purging removes it.`}</span>
        </div>
      ) : null}
      {goingCount > 0 ? (
        <div className={LINE}>
          <Icon icon={Database} size={14} className="mt-px shrink-0 text-fg-3" />
          <span>{`Being removed: ${String(goingCount)} (workspaces and snapshots).`}</span>
        </div>
      ) : null}
      {held.map((r) => (
        <div key={r.thread} className={LINE}>
          <Icon icon={Lock} size={14} className="mt-px shrink-0 text-fg-3" />
          <span>
            {`Under legal hold: ${r.holds.filter((h) => h !== 'machine').join(' and ') || 'its work'} (${r.thread}). It cannot be removed. Release the hold first.`}
          </span>
        </div>
      ))}
      {empty ? <div className="text-[12.5px] text-fg-2">Nothing is kept for it.</div> : null}
    </div>
  );
}

/**
 * Destroy server for the server `serverId`. `onClose` is called on Cancel and after a success; the
 * caller (the runner drawer, the notes of the Runners panel, the unpair dialog) shows the result.
 */
export function DestroyServerDialog({
  serverId,
  onClose,
}: {
  serverId: string;
  onClose: () => void;
}) {
  const ids = useId();
  const me = useCurrentUser().name;
  const server = useServerPoll(serverId).data;
  const check = useQuery({
    ...serverDestroyCheckQuery(serverId),
    refetchOnMount: 'always',
    refetchInterval: (query) => (purgingOf(query.state.data) > 0 ? SERVER_POLL_MS : false),
  });
  const [typed, setTyped] = useState('');
  const [self, setSelf] = useState(false);
  /** The server refused the account: only the manual form is left. */
  const [forced, setForced] = useState(false);
  /** The most work that was being purged at once: the "of Y" of the progress. */
  const [peak, setPeak] = useState(0);

  const name = server?.name ?? '';
  const done = (result: RunnerServer, mode: DestroyMode) => {
    const provider = providerName(result.provider);
    const temporary = result.burst === true;
    notify({
      title:
        mode === 'manual'
          ? result.profiles.length === 0
            ? `${name}’s server is removed`
            : `The runners are retired. Delete the server in ${provider}.`
          : result.state === 'destroying'
            ? temporary
              ? `${name}’s temporary runner is being removed`
              : `${name}’s server is being destroyed`
            : temporary
              ? `${name}’s temporary runner is removed. The cost stops now.`
              : `${name}’s server is destroyed`,
    });
    onClose();
  };
  const destroy = useServerWrite(
    (mode: DestroyMode) => destroyRunnerServer(serverId, mode),
    (result) => {
      done(result, result.state === 'released' ? 'manual' : 'provider');
    },
  );
  const purge = useServerWrite(() => purgeRunnerServer(serverId));

  const purging = purgingOf(check.data);
  if (purging > peak) setPeak(purging);
  if (!server) return null;

  const profiles = check.data?.profiles ?? [];
  const work = profiles.flatMap((p) => p.remaining);
  const active = new Set(work.filter((r) => r.kind === 'active').map((r) => r.thread)).size;
  const held = work.filter((r) => r.kind === 'held').length;
  const hidden = profiles.reduce((n, p) => n + p.hidden.reduce((m, h) => m + h.count, 0), 0);
  const purgeable = check.data?.purgeable ?? 0;
  const allowed = check.data?.allowed === true && purging === 0;

  const owner = server.connection?.owner_name;
  const otherAccount =
    server.provider === 'digitalocean' &&
    server.connection?.scope === 'user' &&
    server.connection.owner_name !== me;
  const manual =
    server.provider === 'aws' ||
    server.state === 'failed' ||
    server.state === 'destroying' ||
    otherAccount ||
    forced;
  const noRunners = server.profiles.length === 0;
  const first = owner?.split(' ')[0] ?? 'its owner';
  const provider = providerName(server.provider);
  const link = providerLink(server);
  const firewall = firewallName(server);

  // A temporary runner (OV5c) is "removed", not "destroyed"; the retire path keeps its words.
  const temporary = server.burst === true;
  const title =
    manual && noRunners
      ? `Remove ${name}’s server?`
      : manual
        ? `Retire the runners on ${name}’s server?`
        : temporary
          ? `Remove ${name}’s server?`
          : `Destroy ${name}’s server?`;
  const ready = allowed && !destroy.isPending && (manual ? noRunners || self : typed === name);
  const canPurge = purgeable > 0 && active === 0 && held === 0 && purging === 0;

  const destroyFailure =
    destroy.isError && !destroy.stepUpRequired
      ? ACCOUNT_REASONS.includes(reasonOf(destroy.error))
        ? reasonOf(destroy.error) === 'cloud_connection_not_yours'
          ? null
          : RECONNECT
        : serverRefusal(destroy.error, 'Could not destroy the server.')
      : null;
  const purgeFailure =
    purge.isError && !purge.stepUpRequired
      ? serverRefusal(purge.error, 'Could not purge the kept work.')
      : null;

  const submit = () => {
    if (!ready) return;
    destroy.mutate(manual ? 'manual' : 'provider', {
      onError: (error) => {
        const reason = reasonOf(error);
        if (ACCOUNT_REASONS.includes(reason)) setForced(true);
        // The server counted again and found work: read what remains.
        if (reason === 'server_in_use') void invalidateRunnerServers();
      },
    });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form
          onSubmit={(event: SyntheticEvent) => {
            event.preventDefault();
            submit();
          }}
          className="flex flex-col"
        >
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>{serverSubtitle(server)}</DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">
            {otherAccount || (forced && server.connection?.scope === 'user') ? (
              <Note icon={Info} warn>
                <b>
                  {`Created with ${owner ? `${owner}’s` : 'someone else’s'} own DigitalOcean account.`}
                </b>{' '}
                {`Only ${first} can destroy it from Wrapt. You can retire the runners here and delete the droplet at DigitalOcean yourself, or ask ${first}.`}
              </Note>
            ) : null}
            {server.provider === 'aws' ? (
              <Note icon={Info} warn>
                <b>Wrapt cannot delete an AWS server.</b> Retire the runners here, then delete the
                stack in AWS yourself. It costs money until you do.
              </Note>
            ) : null}
            {temporary && server.state !== 'failed' ? (
              <Note icon={Info}>
                {server.price_hourly == null
                  ? `${costShort(server)}. Wrapt does not know it.`
                  : `${costShort(server)}. The cost stops when it is removed.`}
              </Note>
            ) : null}
            {check.isPending ? (
              <p className="text-md text-fg-2">Checking what is kept on it…</p>
            ) : null}
            {check.isError ? (
              <p role="alert" className="text-md text-bad-ink">
                Could not check what is kept on this server. Close this and try again.
              </p>
            ) : null}
            {profiles.length > 0 ? (
              <div className="flex flex-col gap-1">
                <span className="text-sm font-medium">Runners on this server</span>
                {profiles.map((p) => (
                  <RunnerWork key={p.name} work={p} />
                ))}
              </div>
            ) : null}
            {purging > 0 ? (
              <div role="status" className="flex flex-col gap-1.5">
                <div className="h-1.5 overflow-hidden rounded-[3px] border border-line bg-sunken">
                  <span
                    className="block h-full bg-accent-ink"
                    style={{ width: `${String(Math.round(((peak - purging) / peak) * 100))}%` }}
                  />
                </div>
                <span className="text-fg-2">{`Purging kept work: ${String(peak - purging)} of ${String(peak)} removed…`}</span>
              </div>
            ) : null}
            {active > 0 ? (
              <Note icon={Info} warn>
                <b>{`${String(active)} ${plural(active, 'thread is', 'threads are')} still running or paused on it.`}</b>{' '}
                {`End ${plural(active, 'it', 'them')} first, or let ${plural(active, 'it', 'them')} finish. Purging never touches a thread of a person.`}
              </Note>
            ) : null}
            {hidden > 0 ? (
              <Note icon={Info} warn>
                <b>{`${String(hidden)} ${plural(hidden, 'thread you cannot open still holds', 'threads you cannot open still hold')} work here.`}</b>{' '}
                {`Their owners, or people who can open them, must end them. They still block ${temporary ? 'removing it' : 'destroying'}. Kept work of threads you cannot open is removed 30 days after they ended.`}
              </Note>
            ) : null}
            {held > 0 ? (
              <Note icon={Info} warn>
                <b>{`${String(held)} ${plural(held, 'workspace is', 'workspaces are')} under legal hold.`}</b>{' '}
                {`It cannot be removed, so the server cannot be ${temporary ? 'removed' : 'destroyed'} until the hold is released.`}
              </Note>
            ) : null}
            {allowed && manual && !noRunners ? (
              <>
                <div className="flex items-center gap-2 text-md">
                  <Checkbox
                    id={`${ids}-self`}
                    aria-label="I will delete it myself"
                    checked={self}
                    onCheckedChange={(on) => {
                      setSelf(on);
                    }}
                  />
                  <label htmlFor={`${ids}-self`}>I will delete it myself</label>
                </div>
                <div className="flex items-center gap-2 text-md">
                  <span className="min-w-0 flex-1 text-fg-2">
                    {server.provider === 'aws' ? (
                      'Delete the stack in AWS.'
                    ) : firewall === null ? (
                      'Delete the droplet in DigitalOcean.'
                    ) : (
                      <>
                        Delete the droplet and its firewall <Mono>{firewall}</Mono> in DigitalOcean.
                      </>
                    )}
                  </span>
                  <ProviderLink server={server} />
                </div>
              </>
            ) : null}
            {allowed && manual && noRunners ? (
              <>
                <Note icon={Info}>
                  {server.provider === 'aws'
                    ? 'Nothing runs on it. Removing it only takes it off this list. If you created the stack in AWS, delete it there yourself.'
                    : 'Nothing runs on it and nothing was created at DigitalOcean. Removing it only takes it off this list.'}
                </Note>
                {link && server.provider === 'aws' ? (
                  <div className="flex items-center gap-2">
                    <span className="flex-1" />
                    <ProviderLink server={server} />
                  </div>
                ) : null}
              </>
            ) : null}
            {allowed && !manual ? (
              <>
                <Note icon={Info}>
                  {`Nothing is kept on it and no thread runs on it. ${temporary ? 'Removing it' : 'Destroying'} deletes the server${firewall === null ? '' : ' and its firewall'} at ${provider}${
                    server.profiles.length === 0
                      ? ''
                      : ` and retires ${server.profiles.length > 1 ? 'both runners' : 'the runner'}`
                  }. This cannot be undone.`}
                </Note>
                <Field label={`Type ${name} to confirm`} htmlFor={`${ids}-confirm`}>
                  <Input
                    id={`${ids}-confirm`}
                    className="font-mono"
                    value={typed}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={name}
                    onChange={(event) => {
                      setTyped(event.target.value);
                    }}
                  />
                </Field>
              </>
            ) : null}
            {destroyFailure ? (
              <p role="alert" className="text-md text-bad-ink">
                {destroyFailure}
              </p>
            ) : null}
            {purgeFailure ? (
              <p role="alert" className="text-md text-bad-ink">
                {purgeFailure}
              </p>
            ) : null}
            {destroy.stepUpPrompt}
            {purge.stepUpPrompt}
          </div>
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            {canPurge ? (
              <Button
                type="button"
                disabled={purge.isPending}
                onClick={() => {
                  purge.mutate(undefined);
                }}
              >
                {`Purge kept work (${String(purgeable)})`}
              </Button>
            ) : null}
            {purging > 0 ? (
              <Button type="button" disabled>
                Purging…
              </Button>
            ) : null}
            <Button
              type="submit"
              variant="primary"
              disabled={!ready}
              className="border-bad-ink bg-bad-ink text-on-primary hover:border-bad-ink hover:bg-bad-ink"
            >
              {manual
                ? noRunners
                  ? 'Remove'
                  : 'Retire the runners'
                : temporary
                  ? 'Remove temporary runner'
                  : 'Destroy server'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
