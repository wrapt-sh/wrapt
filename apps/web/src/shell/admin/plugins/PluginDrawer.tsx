import { Button, Pill, type PillVariant } from '@wrapt/ui';
import { problemText } from '@/shell/plugin-host/PluginNotLoaded';
import { useShellServices } from '@/shell/services';
import { formatDate } from '@/shell/settings/format';
import { Facts, SystemDrawer } from '../system/shared';
import { requiredBy, restoreCandidates, usesWhenInstalled } from './chain';
import type { PluginErrorMessage } from './errors';
import { tierName } from './marketplace-model';
import { Note } from './marketplace-ui';
import {
  actionsFor,
  dependentsOf,
  modulesProvided,
  stateLabel,
  type PluginAction,
  type PluginRow,
  type PluginState,
} from './model';
import { ServiceSection } from './ServiceSection';
import type { ReactNode } from 'react';

const PILL: Record<PluginState, PillVariant> = {
  enabled: 'run',
  disabled: 'idle',
  maintenance: 'draft',
  purged: 'done',
};

/** The mockup's state pill: a dot and the state's name. */
export function StateBadge({ state }: { state: PluginState }) {
  return <Pill variant={PILL[state]}>{stateLabel(state)}</Pill>;
}

const ORDER: readonly PluginAction[] = ['enable', 'disable', 'remove', 'purge'];
const LABELS: Record<PluginAction, string> = {
  enable: 'Enable',
  disable: 'Disable',
  remove: 'Remove',
  purge: 'Purge data…',
};

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h3 className="text-sm font-medium text-fg-3">{title}</h3>
      {children}
    </section>
  );
}

/** A plugin named by another; `state` is null for one the list does not hold. */
interface LinkItem {
  id: string;
  name: string;
  state: PluginState | null;
}

function Linked({ items }: { items: readonly LinkItem[] }) {
  return (
    <ul className="flex flex-col gap-1.5">
      {items.map((item) => (
        <li key={item.id} className="flex items-center gap-2 text-md">
          <span className="min-w-0 grow">
            {item.name}
            <span className="font-mono text-sm text-fg-3"> · {item.id}</span>
          </span>
          {item.state && <StateBadge state={item.state} />}
        </li>
      ))}
    </ul>
  );
}

/** Why a refused change failed; a purge's reasons are one line each. */
export function ErrorNote({ error }: { error: PluginErrorMessage }) {
  return (
    <div
      role="alert"
      className="flex flex-col gap-1 rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md"
    >
      <p className="font-medium text-bad-ink">{error.title}</p>
      <p className="text-fg-2">{error.detail}</p>
      {error.blockers.length > 1 && (
        <ul className="list-disc pl-5 text-fg-2">
          {error.blockers.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

export interface PluginDrawerProps {
  plugin: PluginRow;
  all: readonly PluginRow[];
  /** A change is running: every action is off. */
  busy: boolean;
  /** Why changes are off (offline, read-only maintenance); null when they are on. */
  writeOff: string | null;
  /** The last refused change of this plugin. */
  error: PluginErrorMessage | null;
  /** The step-up prompt, when the last change needed a recent sign-in. */
  prompt: ReactNode;
  onAction: (action: PluginAction) => void;
  /** Opens the review of the newer version. */
  onUpdate: () => void;
  onClose: () => void;
}

/** What the marketplace of a plugin says about the installed version. */
function VersionNote({
  plugin,
  disabled,
  onUpdate,
}: {
  plugin: PluginRow;
  disabled: boolean;
  onUpdate: () => void;
}) {
  const { update, version } = plugin;
  const withdrawn = plugin.withdrawn === true;
  if (!update && !withdrawn) return null;
  return (
    <Note {...(withdrawn ? { tone: 'warn' as const } : {})}>
      <span className="flex items-start gap-2">
        <span className="min-w-0 flex-1">
          <b>
            {withdrawn ? `The publisher withdrew ${version}.` : `Version ${update ?? ''} is there.`}
          </b>
          <br />
          {withdrawn
            ? `It keeps running here. ${update ? `${update} replaces it.` : 'There is no newer version yet.'}`
            : `You have ${version}. Nothing is updated before you have looked at it.`}
        </span>
        {update && (
          <Button size="sm" variant="primary" disabled={disabled} onClick={onUpdate}>
            Update to {update}
          </Button>
        )}
      </span>
    </Note>
  );
}

/** PL3a: what a plugin is, what it needs, what needs it, what it provides and what can be done. */
export function PluginDrawer({
  plugin,
  all,
  busy,
  writeOff,
  error,
  prompt,
  onAction,
  onUpdate,
  onClose,
}: PluginDrawerProps) {
  const { registry, pluginProblems, pluginRefusals } = useShellServices();
  const problem = pluginProblems?.get(plugin.id);
  const refusals = pluginRefusals?.get(plugin.id);
  const actions = actionsFor(plugin, all);
  const requires: LinkItem[] = plugin.requires.map((id) => {
    const found = all.find((p) => p.id === id);
    return { id, name: found?.name ?? id, state: found?.state ?? null };
  });
  const foundation = plugin.foundation === true;
  // A foundation lists everything that needs it, through other plugins too; others the direct ones.
  const dependents = foundation ? requiredBy(plugin, all) : dependentsOf(plugin, all);
  const optionalUsers = usesWhenInstalled(plugin, all);
  const takenDown = foundation && plugin.state !== 'enabled' ? restoreCandidates(plugin, all) : [];
  const parent =
    typeof plugin.cascade_from === 'string' && plugin.state !== 'enabled'
      ? all.find((p) => p.id === plugin.cascade_from)
      : undefined;
  const modules = modulesProvided(plugin, registry.modules);
  const notes = [
    ...new Set(
      ORDER.flatMap((a) => {
        const reason = actions[a].reason;
        return !actions[a].offered && reason !== undefined ? [reason] : [];
      }),
    ),
  ];
  const offered = ORDER.filter((a) => actions[a].offered);
  const kind = plugin.core
    ? 'Core plugin'
    : foundation
      ? 'Foundation plugin'
      : plugin.removable
        ? 'Removable plugin'
        : 'Not removable yet';
  return (
    <SystemDrawer title={plugin.name} onClose={onClose}>
      <div className="flex items-center gap-2">
        <span className="font-mono text-sm text-fg-3">{plugin.id}</span>
        <StateBadge state={plugin.state} />
      </div>
      <p className="text-md text-fg-3">
        {kind} · {plugin.kind} · {tierName(plugin.tier)}
      </p>
      <VersionNote plugin={plugin} disabled={busy} onUpdate={onUpdate} />
      <Facts
        items={[
          [
            'Version',
            <span key="v" className="font-mono">
              {plugin.version}
            </span>,
          ],
          [
            'Marketplace',
            <span key="m" className="font-mono text-sm">
              {plugin.marketplace}
            </span>,
          ],
          ['Core', plugin.core ? 'Yes' : 'No'],
          ['Removable', plugin.removable ? 'Yes' : 'No'],
          ['Updated', formatDate(plugin.updated_at)],
        ]}
      />
      {problem && plugin.state === 'enabled' && (
        <div className="flex flex-col gap-1 rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md">
          <p className="font-medium text-bad-ink">{problemText(problem).heading}</p>
          <p className="text-fg-2">{problemText(problem).line}</p>
          <p className="text-sm break-words text-fg-3">{problem.detail}</p>
        </div>
      )}
      {refusals && plugin.state === 'enabled' && (
        <div className="flex flex-col gap-1 rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md">
          <p className="font-medium text-bad-ink">Part of {plugin.name} is not shown</p>
          {refusals.map(({ point, holder }, i) => (
            <p key={i} className="break-words text-fg-2">
              “{point}” takes one plugin, and {holder} already has it. The rest of {plugin.name}{' '}
              works.
            </p>
          ))}
        </div>
      )}
      <Section title="Requires">
        {requires.length > 0 ? (
          <Linked items={requires} />
        ) : (
          <p className="text-md text-fg-3">Nothing</p>
        )}
      </Section>
      {takenDown.length > 0 && (
        <p className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-fg-2">
          {String(takenDown.length)} {takenDown.length === 1 ? 'plugin was' : 'plugins were'}{' '}
          switched off with {plugin.name}.
        </p>
      )}
      {parent && (
        <p className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-fg-2">
          Switched off with {parent.name}.
        </p>
      )}
      <Section title={foundation ? 'Required by' : 'Dependents'}>
        {dependents.length > 0 ? (
          <>
            <Linked items={dependents} />
            {foundation && (
              <p className="text-sm text-fg-3">
                Switching {plugin.name} off switches these off too.
              </p>
            )}
          </>
        ) : (
          <p className="text-md text-fg-3">No plugin requires it</p>
        )}
      </Section>
      {foundation && (
        <Section title="Uses it when installed">
          {optionalUsers.length > 0 ? (
            <Linked items={optionalUsers} />
          ) : (
            <p className="text-md text-fg-3">No plugin uses it yet</p>
          )}
        </Section>
      )}
      <Section title="Modules">
        {modules.length > 0 ? (
          <ul className="flex flex-wrap gap-1.5">
            {modules.map((m) => (
              <li key={m.id}>
                <Pill>{m.label}</Pill>
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-md text-fg-3">None</p>
        )}
      </Section>
      {/* A runner has the service tier too, but no service health to show. */}
      {plugin.tier === 'service' && plugin.kind !== 'runner' && <ServiceSection plugin={plugin} />}
      <Section title="Actions">
        {prompt}
        {error && <ErrorNote error={error} />}
        {writeOff !== null && (
          <p className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-fg-2">
            Changes are off: {writeOff}.
          </p>
        )}
        {notes.map((note) => (
          <p
            key={note}
            className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-fg-2"
          >
            {note}
          </p>
        ))}
        {offered.length > 0 && (
          <div className="flex flex-wrap gap-2">
            {offered.map((a) => (
              <Button
                key={a}
                variant={a === 'enable' ? 'primary' : 'default'}
                disabled={busy || !actions[a].enabled}
                aria-describedby={actions[a].reason ? `plugin-${a}-why` : undefined}
                className={a === 'purge' ? 'text-bad-ink' : undefined}
                onClick={() => {
                  onAction(a);
                }}
              >
                {LABELS[a]}
              </Button>
            ))}
          </div>
        )}
        {offered.map((a) =>
          actions[a].reason && !actions[a].enabled ? (
            <p key={a} id={`plugin-${a}-why`} className="text-sm text-fg-3">
              {LABELS[a].replace('…', '')}: {actions[a].reason}.
            </p>
          ) : null,
        )}
      </Section>
    </SystemDrawer>
  );
}
