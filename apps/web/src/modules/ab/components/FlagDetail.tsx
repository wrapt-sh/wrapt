import { Button, Pill } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import {
  EntityChip,
  PersonAvatar,
  PersonName,
  notify,
  useCurrentUser,
  useEntity,
} from '@/shell/sdk';
import { changeDate, changeSummary, ruleText, valueText, visibleRules } from '../flags-model';
import { fmtDate } from '../format';
import { flagChangesQuery } from '../requests';
import type { Flag, FlagEnvironment } from '../types';
import { ArchiveDialog, KillDialog, RulesDialog } from './FlagDialogs';
import { restoreFlag } from '../writes';
import { ErrorLine, errorText } from './form';

const SHELL =
  'flex max-w-245 flex-col gap-5.5 px-7 pt-5.5 pb-10 max-[860px]:px-4 max-[860px]:pt-4.5 max-[860px]:pb-8';

const SECTION_TITLE = 'text-[13px] font-semibold';

type Dialog =
  | { kind: 'rules'; environment: string }
  | { kind: 'kill'; environment: string }
  | { kind: 'archive' }
  | null;

function Environment({
  flag,
  env,
  canKill,
  canEdit,
  onRules,
  onKill,
}: {
  flag: Flag;
  env: FlagEnvironment;
  canKill: boolean;
  canEdit: boolean;
  onRules: () => void;
  onKill: () => void;
}) {
  const [problem, setProblem] = useState<string | undefined>();
  const restore = useMutation({
    mutationFn: () => restoreFlag(flag.key, { environment: env.environment }, flag.version),
    onSuccess: () => {
      notify({ title: `${flag.slug}: kill switch off in ${env.environment}` });
    },
    onError: (error) => {
      setProblem(errorText(error, undefined, 'flag'));
    },
  });
  const rules = visibleRules(env);
  return (
    <div
      role="group"
      aria-label={env.environment}
      className="flex flex-col gap-2.5 rounded-md border border-line px-3 py-2.5"
    >
      <div className="flex flex-wrap items-center gap-2">
        <h4 className="text-md font-medium">{env.environment}</h4>
        {env.killed ? <Pill variant="rec">Kill switch on</Pill> : null}
        <span className="flex-1" />
        {canEdit ? (
          <Button size="sm" onClick={onRules} aria-label={`Edit rules, ${env.environment}`}>
            Edit rules
          </Button>
        ) : null}
        {canKill && !env.killed ? (
          <Button size="sm" onClick={onKill} aria-label={`Kill switch, ${env.environment}`}>
            Kill switch…
          </Button>
        ) : null}
        {canKill && env.killed ? (
          <Button
            size="sm"
            disabled={restore.isPending}
            onClick={() => {
              setProblem(undefined);
              restore.mutate();
            }}
            aria-label={`Restore, ${env.environment}`}
          >
            Restore
          </Button>
        ) : null}
      </div>
      {env.killed ? (
        <p className="text-md text-fg-2">
          Serves {valueText(env.kill_value)} to everyone
          {env.kill_reason ? `: ${env.kill_reason}` : '.'}
          {env.killed_at || env.killed_by ? ' Turned on' : ''}
          {env.killed_at ? ` ${fmtDate(env.killed_at)}` : ''}
          {env.killed_by ? (
            <>
              {' by '}
              <PersonName userId={env.killed_by} />
            </>
          ) : null}
        </p>
      ) : null}
      {rules.length === 0 ? (
        <p className="text-md text-fg-3">
          No rules: serves the default ({valueText(flag.default_value)}).
        </p>
      ) : (
        <ol className="m-0 flex list-none flex-col gap-1 p-0 text-md">
          {rules.map((r, i) => (
            <li key={r.id} className="flex gap-2">
              <span className="w-4 text-right font-mono text-xs text-fg-3">{i + 1}</span>
              <span>{ruleText(r)}</span>
            </li>
          ))}
        </ol>
      )}
      <ErrorLine message={problem} />
    </div>
  );
}

function History({ flag }: { flag: Flag }) {
  const changes = useQuery(flagChangesQuery(flag.key, flag.version));
  return (
    <section aria-label="Change history" className="flex flex-col gap-2.5">
      <h3 className={SECTION_TITLE}>Change history</h3>
      {changes.isError ? (
        <p role="alert" className="text-bad-ink">
          The history could not be loaded.
        </p>
      ) : !changes.data ? (
        <p role="status" className="text-fg-3">
          Loading the history
        </p>
      ) : changes.data.length === 0 ? (
        <p className="text-fg-3">No changes yet.</p>
      ) : (
        <ul className="m-0 flex list-none flex-col p-0">
          {changes.data.map((c) => (
            <li
              key={c.id}
              className="flex flex-col gap-0.5 border-b border-line py-2 last:border-b-0"
            >
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-md">
                <span className="font-medium">{changeSummary(c)}</span>
                {c.environment ? <span className="text-fg-3">{c.environment}</span> : null}
                <span className="flex-1" />
                <span className="inline-flex items-center gap-1.5 text-sm text-fg-2">
                  <PersonAvatar userId={c.changed_by} size="sm" />
                  <PersonName userId={c.changed_by} />
                </span>
                <span className="font-mono text-xs text-fg-3">{changeDate(c)}</span>
              </div>
              {c.reason ? <span className="text-sm text-fg-2">{c.reason}</span> : null}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/**
 * The flag detail (not in the mockup: it reuses the experiment pane's header and `.sec` blocks):
 * the header, the rules of each environment with *Edit rules*, the kill switch (reviewers and
 * admins) and *Restore*, the tests that use the flag, *Archive flag…* (owner, reviewers, admins)
 * and the change history.
 */
export function FlagDetail({ refKey }: { refKey: string }) {
  const entity = useEntity(refKey);
  const user = useCurrentUser();
  const [dialog, setDialog] = useState<Dialog>(null);
  if (entity.isError) {
    return (
      <div className={SHELL}>
        <p role="alert" className="text-bad-ink">
          This flag does not exist, or you cannot see it.
        </p>
      </div>
    );
  }
  if (!entity.data) {
    return (
      <div
        role="status"
        aria-label="Loading the flag"
        className="m-6 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
      />
    );
  }
  const flag = entity.data as unknown as Flag;
  const archived = flag.state === 'archived';
  // `ab.reviewers` is not readable by a member: offer the controls, the server refuses.
  const reviewer = user.role !== 'guest';
  const canArchive = !archived && reviewer;
  const close = (): void => {
    setDialog(null);
  };
  const env = (name: string): FlagEnvironment | undefined =>
    flag.environments.find((e) => e.environment === name);
  const open = dialog && dialog.kind !== 'archive' ? env(dialog.environment) : undefined;
  return (
    <div className={SHELL} data-flag-detail={flag.key}>
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
          <span className="font-mono text-xs font-medium text-fg-3">{flag.key}</span>
          {archived ? <Pill variant="idle">Archived</Pill> : <Pill variant="run">Active</Pill>}
          {flag.killed ? <Pill variant="rec">Kill switch on</Pill> : null}
          <span>{flag.flag_type}</span>
          {flag.owner_id ? (
            <span className="inline-flex items-center gap-1.5">
              <PersonAvatar userId={flag.owner_id} size="sm" />
              <PersonName userId={flag.owner_id} />
            </span>
          ) : null}
          <span className="flex-1" />
          {canArchive ? (
            <Button
              size="sm"
              onClick={() => {
                setDialog({ kind: 'archive' });
              }}
            >
              Archive flag…
            </Button>
          ) : null}
        </div>
        <h2 className="text-[21px] leading-[1.25] font-semibold tracking-[-0.015em]">
          {flag.slug}
        </h2>
        {flag.description ? <p className="text-fg-2">{flag.description}</p> : null}
        <p className="text-md text-fg-3">Default value: {valueText(flag.default_value)}</p>
      </div>

      <section aria-label="Environments" className="flex flex-col gap-2.5">
        <h3 className={SECTION_TITLE}>Environments</h3>
        {flag.environments.map((e) => (
          <Environment
            key={e.environment}
            flag={flag}
            env={e}
            canKill={reviewer && !archived}
            canEdit={!archived}
            onRules={() => {
              setDialog({ kind: 'rules', environment: e.environment });
            }}
            onKill={() => {
              setDialog({ kind: 'kill', environment: e.environment });
            }}
          />
        ))}
      </section>

      <section aria-label="Used by" className="flex flex-col gap-2">
        <h3 className={SECTION_TITLE}>Used by</h3>
        {flag.experiments.length === 0 ? (
          <p className="text-fg-3">No test uses this flag.</p>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            {flag.experiments.map((k) => (
              <EntityChip key={k} refId={k} />
            ))}
          </div>
        )}
      </section>

      <History flag={flag} />

      {dialog?.kind === 'rules' && open ? (
        <RulesDialog flag={flag} env={open} onClose={close} />
      ) : null}
      {dialog?.kind === 'kill' && open ? (
        <KillDialog flag={flag} env={open} onClose={close} />
      ) : null}
      {dialog?.kind === 'archive' ? <ArchiveDialog flag={flag} onClose={close} /> : null}
    </div>
  );
}
