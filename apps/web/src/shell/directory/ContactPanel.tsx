import { toApiError } from '@wrapt/api-client/query';
import { Button, DrawerTitle } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useCallback, useEffect, useRef, useState } from 'react';
import { EntityChip } from '../entity/EntityChip';
import { Dsec } from '../parts/Dsec';
import { pluginOf, usePluginDisabledModules } from '../plugins/use-plugin-states';
import { useProjectsState } from '../projects/selectors';
import { useShortcuts, useShortcutScope } from '../keyboard/hooks';
import { RefStateView } from '../refs/RefStateView';
import { unavailableRef, type ResolvedRef } from '../refs/types';
import type { PeekTitleProps } from '../sdk/manifest';
import { useShellServices } from '../services';
import { useCurrentUser } from '../user-hook';
import {
  AccountRows,
  AttributeRow,
  HiddenText,
  IdentifierRow,
  PluginTag,
  RelationRow,
  Rows,
  SectionText,
  type IsOff,
} from './contact-parts';
import { directoryPeekQuery, type DirectoryMerge, type DirectoryPeek } from './directory-api';
import { MergeContactsDialog } from './MergeContactsDialog';
import { LINKROW, MergeRow } from './MergeRow';
import { UndoMergeDialog } from './UndoMergeDialog';

/** Why a record may be the same one, in the order that says the most. */
const REASONS: readonly (readonly [string, string])[] = [
  ['same_email_match_key', 'same address'],
  ['same_organization_and_name', 'same organization and name'],
  ['same_name', 'same name'],
];
const reason = (evidence: readonly string[]): string =>
  REASONS.find(([id]) => evidence.includes(id))?.[1] ?? 'looks the same';

const and = (names: readonly string[]): string =>
  names.length < 2 ? names.join('') : `${names.slice(0, -1).join(', ')} and ${names.at(-1) ?? ''}`;

/**
 * Off for the instance, as the server says, or every module of the plugin is off in the project of
 * the contact, which need not be the one of the page below. Of a project the reader does not have,
 * only the instance's word is known.
 */
function useIsOff(project: ResolvedRef['project']): IsOff {
  const { registry } = useShellServices();
  const { enabled, projects } = useProjectsState();
  const pluginOff = usePluginDisabledModules();
  return useCallback(
    (plugin, state) => {
      if (state !== 'enabled') return true;
      const switches = enabled ? projects.find((p) => p.id === project?.id)?.modules : undefined;
      const own = registry.modules.filter((m) => pluginOf(m) === plugin);
      return (
        own.length > 0 &&
        own.every(
          (m) =>
            pluginOff.includes(m.id) || switches?.some((s) => s.id === m.id && !s.enabled) === true,
        )
      );
    },
    [registry, enabled, projects, project?.id, pluginOff],
  );
}

/** "Known to CRM and Meetings · CRM is off", under the name. */
function knownLine(known: DirectoryPeek['known_to'], isOff: IsOff): string {
  if (known.length === 0) return 'No plugin knows this contact any more';
  const off = known.filter((k) => isOff(k.plugin, k.state)).map((k) => ` · ${k.name} is off`);
  return `Known to ${and(known.map((k) => k.name))}${off.join('')}`;
}

/** While a dialog is open over the drawer, Esc closes the dialog alone. */
function useDialogEsc(open: boolean, close: () => void): void {
  const scope = 'overlay:contact-dialog' as const;
  useShortcutScope(scope, open);
  useShortcuts(
    open
      ? [
          {
            id: 'contact-dialog.close',
            keys: 'esc',
            scope,
            group: 'Contact',
            label: 'Close dialog',
            run: close,
          },
        ]
      : [],
  );
}

const Nothing = ({ children }: { children: string }) => (
  <p className="text-md text-fg-3">{children}</p>
);

/** What the plugins know of a person or an organization, in the order of the mockup. */
function Contact({ contact, isOff }: { contact: DirectoryPeek; isOff: IsOff }) {
  const admin = useCurrentUser().role === 'admin';
  const [undoing, setUndoing] = useState<DirectoryMerge>();
  const [reviewing, setReviewing] = useState<string>();
  const closeDialog = () => {
    setUndoing(undefined);
    setReviewing(undefined);
  };
  useDialogEsc(undoing !== undefined || reviewing !== undefined, closeDialog);
  const kind = contact.kind === 'person' ? 'person' : 'organization';
  const { identifiers, relations, accounts, people, merges, candidates, attributes } = contact;
  return (
    <>
      <Dsec title="Identifiers">
        {identifiers.length + relations.length === 0 ? (
          <Nothing>None</Nothing>
        ) : (
          <Rows>
            {identifiers.map((i, n) => (
              <IdentifierRow
                key={`${i.kind}-${String(n)}`}
                identifier={i}
                organization={contact.kind === 'organization'}
                isOff={isOff}
              />
            ))}
            {relations.map((r) => (
              <RelationRow key={`${r.kind}-${r.target.ref}`} relation={r} isOff={isOff} />
            ))}
          </Rows>
        )}
      </Dsec>
      {accounts.length > 0 ? (
        <Dsec title={accounts.length === 1 ? 'Product account' : 'Product accounts'}>
          <Rows>
            {accounts.map((a, n) => (
              <AccountRows key={a.value ?? n} account={a} isOff={isOff} />
            ))}
          </Rows>
        </Dsec>
      ) : null}
      {people.length > 0 ? (
        <Dsec title="People known">
          <span className="flex flex-wrap gap-[5px]">
            {people.map((p) => (
              <EntityChip key={p.ref} refId={p.ref} title={p.name ?? undefined} />
            ))}
          </span>
        </Dsec>
      ) : null}
      {contact.known_to.length > 0 ? (
        <Dsec title="Known to">
          <ul className="flex flex-col gap-2">
            {contact.known_to.map((k) => (
              <li key={k.plugin} className={LINKROW}>
                <PluginTag plugin={k} isOff={isOff} />
              </li>
            ))}
          </ul>
        </Dsec>
      ) : null}
      <Dsec title="Merges">
        {merges.length === 0 ? (
          <Nothing>No merges</Nothing>
        ) : (
          <ul className="flex flex-col gap-2">
            {merges.map((m) => (
              <li key={m.merge_id} className={LINKROW}>
                <MergeRow
                  merge={m}
                  kind={kind}
                  undoLabel="Undo"
                  onUndo={() => {
                    setUndoing(m);
                  }}
                />
              </li>
            ))}
          </ul>
        )}
      </Dsec>
      {candidates ? (
        <Dsec title="Possible duplicates">
          {candidates.length === 0 ? (
            <Nothing>None</Nothing>
          ) : (
            <ul className="flex flex-col gap-2">
              {candidates.map((c) => (
                <li key={c.ref} className={LINKROW}>
                  <span className="min-w-0 flex-1">
                    <span className="font-mono">{c.ref}</span> {c.name ? `${c.name} · ` : ''}
                    {reason(c.evidence)}
                  </span>
                  {contact.can_merge ? (
                    <Button
                      size="sm"
                      aria-label={`Review merge with ${c.ref}`}
                      onClick={() => {
                        setReviewing(c.ref);
                      }}
                    >
                      Review merge…
                    </Button>
                  ) : null}
                </li>
              ))}
            </ul>
          )}
        </Dsec>
      ) : null}
      {contact.sections.map((s) => (
        <Dsec key={s.id} title={`${s.title} (${s.name})`}>
          {s.available ? (
            <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-md max-sm:grid-cols-[110px_minmax(0,1fr)]">
              {s.fields.map((f) => (
                <div key={f.id} className="contents">
                  <dt className="text-fg-3">{f.label}</dt>
                  <dd>
                    <SectionText value={f.value} />
                  </dd>
                </div>
              ))}
            </dl>
          ) : (
            <Nothing>{`${s.title} could not be loaded`}</Nothing>
          )}
        </Dsec>
      ))}
      {attributes.length > 0 ? (
        <Dsec title="Details">
          <Rows>
            {attributes.map((a) => (
              <AttributeRow key={a.key} attribute={a} isOff={isOff} />
            ))}
          </Rows>
        </Dsec>
      ) : null}
      {admin ? null : <Nothing>Only admins can merge or undo merges.</Nothing>}
      {reviewing === undefined ? null : (
        <MergeContactsDialog contact={contact} otherRef={reviewing} onClose={closeDialog} />
      )}
      {undoing ? (
        <UndoMergeDialog into={contact.ref} kind={kind} merge={undoing} onClose={closeDialog} />
      ) : null}
    </>
  );
}

/**
 * The panel of a person or an organization (ADR-0126 section 8): what every plugin knows of it,
 * without the CRM. The peek drawer draws it for a contact the server sends here and has already
 * resolved the ref, so the resolver's `name` stands at once; as soon as the contact's own answer is
 * here, only that says which name the reader sees. `onGone` asks the drawer to resolve again when
 * the open contact was merged away, deleted or closed to the reader.
 */
export default function ContactPanel({
  refId,
  name,
  project,
  titleProps,
  onGone,
}: {
  refId: string;
  name: string;
  project: ResolvedRef['project'];
  titleProps: PeekTitleProps;
  onGone: (() => void) | undefined;
}) {
  // Read at every opening, over what is cached: the plugins' sections have no event of their own.
  const peek = useQuery({ ...directoryPeekQuery(refId), refetchOnMount: 'always' });
  const isOff = useIsOff(project);
  const missing = peek.isError && toApiError(peek.error).status === 404;
  const contact = missing ? undefined : peek.data;
  const gone = missing || (contact !== undefined && contact.status !== 'active');

  // Only a contact this panel has shown can go; the first answer is the resolver's word.
  const shown = useRef(false);
  useEffect(() => {
    if (!gone) {
      if (contact) shown.current = true;
    } else if (shown.current) {
      shown.current = false;
      onGone?.();
    }
  }, [gone, contact, onGone]);

  return (
    <>
      <div className="flex flex-col gap-1">
        <DrawerTitle
          {...titleProps}
          className="text-[18px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none"
        >
          {missing ? 'Not found' : contact ? (contact.name ?? contact.ref) : name}
        </DrawerTitle>
        {contact?.name_hidden ? (
          <p className="flex items-center gap-1.5 text-md text-fg-3">
            <HiddenText label="Name" needs={contact.name_hidden.needs} sources={contact.known_to} />
          </p>
        ) : null}
        {contact ? (
          <p className="text-base text-fg-3">{knownLine(contact.known_to, isOff)}</p>
        ) : null}
      </div>
      {missing ? <RefStateView resolved={unavailableRef(refId)} level={3} headless /> : null}
      {contact ? <Contact contact={contact} isOff={isOff} /> : null}
      {peek.isPending ? <p className="text-md text-fg-2">Loading…</p> : null}
      {peek.isError && !missing && !contact ? (
        <div role="alert" className="flex flex-col items-start gap-3">
          <p className="text-md">Could not load this item.</p>
          <Button
            size="sm"
            onClick={() => {
              void peek.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : null}
    </>
  );
}
