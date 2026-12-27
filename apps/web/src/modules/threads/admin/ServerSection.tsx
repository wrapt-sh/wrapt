import type { RunnerServer, RunnerServerRef, ServerProvider } from '@wrapt/api-client/platform';
import { Button, Icon, Pill } from '@wrapt/ui';
import { Info, Link as LinkIcon, Lock } from 'lucide-react';
import type { ReactNode } from 'react';
import { Section } from '../context/Section';
import { costLabel, costLong, dayText, usageRow } from './burst-format';
import { serverStateLabel } from './runner-copy';
import { Kv, Mono, Note } from './RunnerParts';
import { skillDay } from './skill-md';
import { useServerPoll } from './use-servers';

/*
 * The Server section of the runner drawer (OV4d; mockup `crServerSection`, `crStatePill`,
 * `crStateNote`): where the machine lives, who made it and with which account, where it is in
 * its life, and the way to destroy it. The shared words of a server (its provider, its link, its
 * size line) live here too: the Destroy server dialog and the notes in the Runners panel use them.
 */

export const DROPLETS_URL = 'https://cloud.digitalocean.com/droplets';

const PROVIDER_NAME: Record<ServerProvider, string> = {
  digitalocean: 'DigitalOcean',
  aws: 'AWS',
};
export const providerName = (provider: ServerProvider): string => PROVIDER_NAME[provider];

/** "Provider · region · size", the subtitle of the destroy and unpair dialogs. */
export const serverSubtitle = (server: RunnerServer): string =>
  `${providerName(server.provider)} · ${server.region} · ${server.size}`;

/**
 * The price beside the size: a month of a droplet (the hourly price over the 672 hours DigitalOcean
 * bills a month at most, to the dollar), or the hour of an AWS instance as AWS states it. A temporary server
 * always shows the hour (it is paid by the hour). Nothing when the price is not known.
 */
export function priceText(server: RunnerServer): string | null {
  const hourly = server.price_hourly;
  if (hourly == null) return null;
  return server.provider === 'digitalocean' && server.burst !== true
    ? `$${String(Math.round(hourly * 672))} a month`
    : `$${String(hourly)} an hour`;
}

/**
 * The name of the firewall Wrapt made for a DigitalOcean server created from a computer with no
 * stable address (the provider's own name for it, which the person looks for when deleting the
 * server by hand); `null` for a server with no firewall of its own.
 */
export const firewallName = (server: RunnerServer): string | null =>
  server.firewall_port == null ? null : `wrapt-server-${server.id}`;

/** Where the person deletes the server themselves: the AWS stack, or the droplets list. */
export function providerLink(server: RunnerServer): { href: string; label: string } | null {
  if (server.provider === 'aws')
    return server.stack_url ? { href: server.stack_url, label: 'Open the AWS stack list' } : null;
  return { href: DROPLETS_URL, label: 'Open DigitalOcean' };
}

/** A button-looking link that opens the provider in a new tab. */
export function ProviderLink({ server }: { server: RunnerServer }) {
  const link = providerLink(server);
  if (!link) return null;
  return (
    <Button
      size="sm"
      nativeButton={false}
      // eslint-disable-next-line jsx-a11y/anchor-has-content -- the Button renders the children
      render={<a href={link.href} target="_blank" rel="noopener noreferrer" />}
    >
      <Icon icon={LinkIcon} size={14} />
      {link.label}
    </Button>
  );
}

/** The part of a DigitalOcean account's label that is not the owner's name: "(ines@…)" becomes "ines@…". */
function accountDetail(label: string | null | undefined, owner: string | null | undefined) {
  if (!label) return null;
  if (owner && label.startsWith(`${owner} (`) && label.endsWith(')'))
    return label.slice(owner.length + 2, -1);
  return label;
}

/** Which account made the server (mockup `acct`). */
function createdWith(server: RunnerServer): string {
  if (server.provider === 'aws')
    return server.created_by
      ? `The AWS account ${server.created_by} opened the link in`
      : 'The AWS account the link was opened in';
  const connection = server.connection;
  if (!connection) return 'Not recorded';
  if (connection.scope === 'user') {
    const detail = accountDetail(connection.label, connection.owner_name);
    return `${connection.owner_name ? `${connection.owner_name}’s` : 'A person’s'} own DigitalOcean account${detail ? ` (${detail})` : ''}`;
  }
  return `Company account: ${connection.label ?? 'DigitalOcean'}`;
}

type Shown =
  'creating' | 'running' | 'unpaired' | 'gone' | 'failed' | 'destroying' | 'destroyed' | 'released';

/** The mockup's state of a server: a running one whose machine never paired is "Not paired". */
export function shownState(server: RunnerServer): Shown {
  switch (server.state) {
    case 'requested':
    case 'creating':
      return 'creating';
    case 'running':
      return server.pairing == null ? 'unpaired' : 'running';
    default:
      return server.state;
  }
}

/** The mockup's `crStatePill`: the words of `serverStateLabel` in the mockup's tones. */
export function ServerPill({ server }: { server: RunnerServer }) {
  const label = serverStateLabel(server.state, server.pairing, server.provider);
  switch (shownState(server)) {
    case 'running':
      return <Pill variant="run">{label}</Pill>;
    case 'destroyed':
      return <Pill variant="draft">{label}</Pill>;
    case 'gone':
    case 'failed':
      return (
        <Pill variant="idle" className="text-bad-ink">
          {label}
        </Pill>
      );
    default:
      return (
        <Pill variant="idle" className="text-warn-ink">
          {label}
        </Pill>
      );
  }
}

/** The note under the rows (mockup `crStateNote`). */
function StateNote({ server }: { server: RunnerServer }): ReactNode {
  const provider = providerName(server.provider);
  switch (shownState(server)) {
    case 'creating':
      return (
        <Note icon={Info}>
          Wrapt is creating the server and installing the runner. This takes a few minutes.
        </Note>
      );
    case 'unpaired':
      return (
        <Note icon={Info} warn>
          The server is up, but the runner has not paired. The setup may have failed; check the
          server’s console. The one-time token expires 60 minutes after it was created.
        </Note>
      );
    case 'gone':
      return (
        <Note icon={Info} warn>
          <b>This server was deleted outside Wrapt.</b> Threads cannot start on it. Retire the
          runner, or create a new server.
        </Note>
      );
    case 'failed':
      return (
        <Note icon={Info} warn>
          <b>The server was not created.</b> {server.error ?? 'The provider did not create it.'}
        </Note>
      );
    case 'destroying':
      return (
        <Note icon={Info}>
          <b>Destroying.</b>{' '}
          {server.error ??
            `Wrapt is deleting the server at ${provider}. It finishes on its own; the runner is already retired.`}
        </Note>
      );
    case 'destroyed':
      return (
        <Note icon={Lock}>
          <b>
            {server.burst === true
              ? server.destroyed_at
                ? `Removed on ${dayText(server.destroyed_at)}`
                : 'Removed'
              : server.destroyed_at
                ? `Destroyed on ${skillDay(server.destroyed_at)}`
                : 'Destroyed'}
            {server.destroyed_by ? ` by ${server.destroyed_by}` : ''}.
          </b>{' '}
          The server is gone and so is anything kept on it. The runner’s thread history stays.
        </Note>
      );
    case 'released':
      return (
        <>
          <Note icon={Info} warn>
            <b>Delete {server.provider === 'aws' ? 'the stack' : 'the droplet'} yourself.</b> The
            runners are retired, but the server still exists and still costs money until you delete
            it.
          </Note>
          <div className="mt-2 flex items-center gap-2">
            <span className="flex-1" />
            <ProviderLink server={server} />
          </div>
        </>
      );
    case 'running':
      return null;
  }
}

/**
 * The Server section of a runner on a server Wrapt created. It reads the server again while it
 * moves. Destroy server is offered whatever the runner's state (an unpaired runner can leave its
 * server running), unless the server is gone or released. While it is destroying it is offered only
 * when the delete did not go through (the server has a reason): the dialog then asks for the manual
 * form.
 */
export function ServerSection({
  server: ref,
  onDestroy,
}: {
  server: RunnerServerRef;
  onDestroy: () => void;
}) {
  const server = useServerPoll(ref.id).data;
  if (!server) return null;
  const price = priceText(server);
  const canDestroy =
    server.state === 'destroying'
      ? Boolean(server.error)
      : server.state !== 'destroyed' && server.state !== 'released';
  const use = server.burst === true ? usageRow(server) : null;
  const rows: [string, ReactNode][] = [
    ['State', <ServerPill key="state" server={server} />],
    ['Provider', providerName(server.provider)],
    ['Region', <Mono key="region">{server.region}</Mono>],
    [
      'Size',
      <>
        <Mono>{server.size}</Mono>
        {price ? ` · ${price}` : null}
      </>,
    ],
    ...(server.public_ipv4
      ? [['Address', <Mono key="address">{server.public_ipv4}</Mono>] as [string, ReactNode]]
      : []),
    ...(server.firewall_port == null
      ? []
      : [['Firewall', `Only port ${String(server.firewall_port)} is open`] as [string, ReactNode]]),
    [
      'Created by',
      server.created_by
        ? `${server.created_by} on ${skillDay(server.created_at)}`
        : skillDay(server.created_at),
    ],
    ['Created with', createdWith(server)],
    ...(server.profiles.length > 1
      ? [
          [
            'Serves',
            server.profiles.map((name, i) => (
              <span key={name}>
                {i > 0 ? ', ' : null}
                <Mono>{name}</Mono>
              </span>
            )),
          ] as [string, ReactNode],
        ]
      : []),
    // A temporary runner (OV5c): what it is doing and what it has cost, with the basis of the figure.
    ...(use === null ? [] : [use]),
    ...(server.burst === true
      ? [[costLabel(server), costLong(server)] as [string, ReactNode]]
      : []),
  ];
  return (
    <Section title="Server">
      <div className="flex flex-col gap-2">
        <Kv rows={rows} />
        <StateNote server={server} />
        {canDestroy ? (
          <div className="flex items-center gap-2 text-md">
            <span className="min-w-0 flex-1">
              {server.burst === true
                ? 'Delete the server and retire its runner. Work kept on it is lost. The cost stops.'
                : 'Delete the server and retire every runner on it. Work kept on it is lost.'}
            </span>
            <Button size="sm" className="text-bad-ink" onClick={onDestroy}>
              {server.burst === true ? 'Remove temporary runner' : 'Destroy server'}
            </Button>
          </div>
        ) : null}
      </div>
    </Section>
  );
}
