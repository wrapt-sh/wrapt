import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, cn } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Check, X } from 'lucide-react';
import { useState } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { SELECT_CLASS } from '@/shell/projects/admin/ui';
import { useShellServices } from '@/shell/services';
import { LoadingState } from '@/shell/states/States';
import { Facts, Field, SystemDrawer } from '../system/shared';
import { marketplaceErrorMessage, type MarketplaceErrorMessage } from './marketplace-errors';
import {
  dependencyLine,
  firstChoice,
  hasInstalled,
  permissionSections,
  readsInBackground,
  signatureLine,
  TIER_LABEL,
  versionOptionLabel,
  type PermissionRow,
} from './marketplace-model';
import { CheckRow, Dsec, Note, RefusalNote, Step, TAG } from './marketplace-ui';
import {
  installPlugin,
  planQuery,
  refreshAfterMarketplaceChange,
  upgradePlugin,
  type InstallPlan,
  type MarketplacePlugin,
  type MarketplaceView,
} from './marketplaces-api';

/** ADR-0115 section 5: said before any approval of a native plugin. */
const NATIVE_PRIVILEGES =
  "A native plugin is compiled into the server and runs with the server's full privileges. Install it only if you trust whoever wrote and reviewed it.";

function PermissionLine({ row }: { row: PermissionRow }) {
  return (
    <div
      className={cn(
        'flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1 text-sm',
        row.kind === 'added' &&
          'border-warn bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]',
      )}
    >
      <span
        className={cn(
          'min-w-0 flex-1 font-mono break-words',
          row.kind === 'removed' && 'text-fg-3 line-through',
        )}
      >
        {row.text}
      </span>
      {row.kind === 'added' && (
        <span className="inline-flex h-[18px] items-center rounded-[5px] px-2 text-2xs text-warn-ink shadow-[inset_0_0_0_1px_var(--line)]">
          Widened
        </span>
      )}
      {row.kind === 'removed' && <span className="text-2xs text-fg-3">Removed</span>}
    </div>
  );
}

function PlanBody({
  plan,
  upgrade,
  reviewed,
  onReviewed,
  locked,
  built,
}: {
  plan: InstallPlan;
  upgrade: boolean;
  reviewed: boolean;
  onReviewed: (value: boolean) => void;
  /** The plan is being read again: it cannot be approved until the new one is shown. */
  locked: boolean;
  /** The server's instructions once the build request is recorded; the plan's steps until then. */
  built: readonly string[] | null;
}) {
  const sig = signatureLine(plan);
  const native = plan.outcome === 'needs_admin_build';
  const program = plan.tier === 'process';
  const sections = permissionSections(plan);
  const background = readsInBackground(plan);
  return (
    <>
      <Dsec title="Signature">
        <div className="flex items-start gap-2 text-md">
          {sig.ok ? (
            <Check aria-hidden="true" className="mt-px size-3.5 flex-none text-good-ink" />
          ) : (
            <X aria-hidden="true" className="mt-px size-3.5 flex-none text-warn-ink" />
          )}
          <span>{sig.text}</span>
        </div>
      </Dsec>
      <Dsec title="Pinned source">
        <Facts
          items={[
            [
              'Commit',
              <span key="c" className="font-mono">
                {plan.commit.slice(0, 12)}
              </span>,
            ],
            [
              'sha256',
              <span key="s" className="font-mono">
                {plan.sha256.slice(0, 16)}…
              </span>,
            ],
          ]}
        />
      </Dsec>
      <Dsec title="Needs">
        {plan.dependencies.length > 0 ? (
          plan.dependencies.map((d) => (
            <div
              key={d.id}
              className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-md"
            >
              <span className="min-w-0 flex-1">
                <span>{d.name}</span>
                <span className="font-mono text-2xs text-fg-3">{` · ${d.id} ${d.required}`}</span>
              </span>
              <span
                className={cn(
                  'inline-flex items-center gap-1 text-sm',
                  d.satisfied ? 'text-good-ink' : 'text-bad-ink',
                )}
              >
                {d.satisfied ? (
                  <Check aria-hidden="true" className="size-3.5" />
                ) : (
                  <X aria-hidden="true" className="size-3.5" />
                )}
                {dependencyLine(d)}
              </span>
            </div>
          ))
        ) : (
          <div className="text-md text-fg-3">No other plugin needed</div>
        )}
      </Dsec>
      <Dsec
        title={
          upgrade
            ? `Permission changes since ${plan.installed_version ?? ''}`
            : 'Permissions it asks for'
        }
      >
        {upgrade && (
          <div className="text-sm text-fg-3">
            {plan.widened
              ? 'This version asks for more than the installed one. Added rows are marked; removed rows are struck through.'
              : 'Nothing is added compared with the installed version.'}
          </div>
        )}
        {sections.map((section) => (
          <div key={section.key} className="flex flex-col gap-1">
            <div className="mt-1.5 flex justify-between text-sm font-medium text-fg-2">
              <span>{section.label}</span>
              <span className="font-mono text-fg-3">{section.rows.length}</span>
            </div>
            {section.rows.length === 0 ? (
              <div className="px-0.5 pt-0.5 text-sm text-fg-3">None</div>
            ) : (
              section.rows.map((row) => (
                <PermissionLine key={`${row.kind}:${row.text}`} row={row} />
              ))
            )}
          </div>
        ))}
        {background !== null && <div className="mt-1.5 text-sm text-fg-2">{background}</div>}
      </Dsec>
      {native ? (
        <Dsec title="Needs admin build">
          <div className="rounded-[7px] border border-line-2 bg-sunken px-3 py-2.5 text-md">
            <b>This is a native plugin: it is compiled into Wrapt.</b> Installing it needs a new
            build by an admin.
            <div className="mt-2 text-warn-ink">{NATIVE_PRIVILEGES}</div>
            <ol className="mt-2 flex list-decimal flex-col gap-1 pl-5">
              {(built ?? plan.build_steps).map((step) => (
                <Step key={step} text={step} />
              ))}
            </ol>
          </div>
        </Dsec>
      ) : (
        <Dsec title="Approving this exact plan">
          <div className="text-md text-fg-3">
            Your approval covers exactly this version, commit, hash and permission list. The server
            checks again before it installs. Plan{' '}
            <span className="font-mono">{plan.plan_digest.slice(0, 12)}</span>
          </div>
        </Dsec>
      )}
      {native && (
        <div className="text-md text-fg-3">
          Plan <span className="font-mono">{plan.plan_digest.slice(0, 12)}</span> is recorded with
          the request.
        </div>
      )}
      {/* The same words as `wrapt plugin install` (crates/apps/cli/src/plugin.rs). */}
      {program && (
        <Note tone="warn">
          <b>This plugin is a program.</b> It runs on this server&apos;s computer with the
          server&apos;s rights. What you approve limits what it may do in Wrapt, not on the
          computer.
        </Note>
      )}
      {plan.requires_approval ? (
        <CheckRow checked={reviewed} onChange={onReviewed} disabled={built !== null || locked}>
          I reviewed these permissions
        </CheckRow>
      ) : (
        <Note>
          No new permissions. This instance installs updates that add nothing without asking again.
        </Note>
      )}
    </>
  );
}

/**
 * Install or upgrade one plugin of a marketplace (PL3b, ADR-0115): the signature, the pinned
 * source, the dependencies and the permission review list by list (on an upgrade, the diff with the
 * widened rows marked). Approving sends the plan's digest, so the server installs exactly what was
 * reviewed. A native plugin is not installed: its request is recorded with the build steps.
 */
export function InstallDrawer({
  marketplace,
  plugin,
  onClose,
}: {
  marketplace: MarketplaceView;
  plugin: MarketplacePlugin;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const write = useWriteState();
  const upgrade = hasInstalled(plugin);
  const latest = plugin.latest_version ?? null;
  const [version, setVersion] = useState(firstChoice(plugin) ?? '');
  // The digest of the plan the admin ticked: a replacement plan with another digest is not approved.
  const [reviewedDigest, setReviewedDigest] = useState<string | null>(null);
  const [error, setError] = useState<MarketplaceErrorMessage | null>(null);
  const [built, setBuilt] = useState<string[] | null>(null);

  const plan = useQuery({
    ...planQuery(api, { marketplace: marketplace.id, id: plugin.id, version }),
    enabled: version !== '',
  });
  const planned = plan.data;
  const planError = plan.isError ? marketplaceErrorMessage(plan.error, 'read the plan') : null;

  const installing = useMutation({
    // The key is made at the click, so an automatic retry of the call carries the same one.
    mutationFn: guardedMutationFn((input: { digest: string; key: string }) =>
      upgrade
        ? upgradePlugin(api, plugin.id, { version, approve: input.digest }, input.key)
        : installPlugin(
            api,
            { marketplace: marketplace.id, id: plugin.id, version, approve: input.digest },
            input.key,
          ),
    ),
    onSettled: () => {
      refreshAfterMarketplaceChange(api);
    },
  });

  const verb = upgrade ? 'Update' : 'Install';
  // The plan carries the manifest's display name; the catalog's is the label until it loads.
  const name = planned?.name ?? plugin.name;
  const native = planned?.outcome === 'needs_admin_build';
  const need = planned?.requires_approval ?? true;
  const busy = installing.isPending;
  const rereading = plan.isFetching;
  const reviewed = planned !== undefined && reviewedDigest === planned.plan_digest;

  const run = () => {
    if (!planned || busy || rereading || built !== null || (need && !reviewed)) return;
    setError(null);
    installing.mutate(
      { digest: planned.plan_digest, key: newIdempotencyKey() },
      {
        onSuccess: (outcome) => {
          stepUp.dismiss();
          if (outcome.outcome === 'needs_admin_build') {
            setBuilt(outcome.instructions);
            notify({ title: `Build request recorded for ${name} ${version}` });
            return;
          }
          notify({ title: `${name} ${version} is ${upgrade ? 'updated' : 'installed'}` });
          onClose();
        },
        onError: (e) => {
          if (stepUp.handle(e)) return;
          const message = marketplaceErrorMessage(e, `${verb.toLowerCase()} ${name}`);
          setError(message);
          if (message.code === 'permission_review_required') {
            // The plan changed since it was read: show the new one and ask again.
            setReviewedDigest(null);
            void plan.refetch();
          }
        },
      },
    );
  };

  return (
    <SystemDrawer title={`${verb} ${name}`} onClose={onClose}>
      <div className="flex items-center gap-2">
        <span className="font-mono text-sm text-fg-3">{plugin.id}</span>
        <span className={TAG}>{TIER_LABEL[plugin.tier] ?? plugin.tier}</span>
      </div>
      <p className="text-md text-fg-3">
        {plugin.publisher ?? 'Unknown publisher'} · {plugin.kind} · {plugin.license} · from{' '}
        {marketplace.name}
      </p>
      {stepUp.prompt}
      {error && <RefusalNote error={error} />}
      {built !== null && (
        <Note>
          <b>Build request recorded.</b> {name} {version} waits for an admin build.
        </Note>
      )}
      <Field label="Version">
        {(id) => (
          <>
            <select
              id={id}
              className={SELECT_CLASS}
              value={version}
              disabled={busy || built !== null}
              onChange={(event) => {
                setVersion(event.target.value);
                setReviewedDigest(null);
                setError(null);
              }}
            >
              {version === '' && (
                <option value="" disabled>
                  Choose a version
                </option>
              )}
              {plugin.versions.map((v) => (
                <option key={v.version} value={v.version}>
                  {versionOptionLabel(v, latest)}
                </option>
              ))}
            </select>
            {plugin.installed_version !== null && plugin.installed_version !== undefined && (
              <span className="text-sm text-fg-3">
                Installed now: <span className="font-mono">{plugin.installed_version}</span>
              </span>
            )}
          </>
        )}
      </Field>
      {plan.isLoading && <LoadingState label="Checking the version" />}
      {planError && <RefusalNote error={planError} />}
      {planned && (
        <PlanBody
          plan={planned}
          upgrade={upgrade}
          reviewed={reviewed}
          onReviewed={(value) => {
            setReviewedDigest(value ? planned.plan_digest : null);
          }}
          locked={rereading}
          built={built}
        />
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          variant="primary"
          disabled={
            !planned || busy || rereading || built !== null || (need && !reviewed) || write.disabled
          }
          onClick={run}
        >
          {native
            ? 'Record build request'
            : version === ''
              ? verb
              : `${upgrade ? 'Update to' : 'Install'} ${version}`}
        </Button>
        <Button onClick={onClose}>{built === null ? 'Cancel' : 'Close'}</Button>
      </div>
    </SystemDrawer>
  );
}
