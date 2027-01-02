import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { Facts, Field } from '../system/shared';
import { marketplaceErrorMessage, type MarketplaceErrorMessage } from './marketplace-errors';
import { CheckRow, Eyebrow, KeyList, Note, RefusalNote, TAG } from './marketplace-ui';
import {
  addMarketplace,
  marketplaceUsageQuery,
  previewMarketplace,
  refreshAfterMarketplaceChange,
  refreshMarketplace,
  type MarketplaceAddBody,
  type MarketplacePreview,
  type MarketplaceSourceBody,
  type MarketplaceView,
} from './marketplaces-api';

/** The mockup's `.modal` sections: a header, a body and a footer with Cancel first. */
function Shell({
  title,
  description,
  footer,
  onClose,
  children,
}: {
  title: string;
  description?: ReactNode;
  footer: ReactNode;
  onClose: () => void;
  children: ReactNode;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {description !== undefined && <DialogDescription>{description}</DialogDescription>}
        </DialogHeader>
        <DialogBody>{children}</DialogBody>
        <DialogFooter>{footer}</DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Add marketplace (PL3b, ADR-0115): the URL, ref and subfolder, then a preview of the index, then
 * the admin approves the signing keys by their fingerprints or accepts an unsigned index. Nothing
 * is stored until the last step.
 */
export function AddMarketplaceDialog({ onClose }: { onClose: () => void }) {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const write = useWriteState();
  const [url, setUrl] = useState('');
  const [ref, setRef] = useState('');
  const [subdir, setSubdir] = useState('');
  const [preview, setPreview] = useState<MarketplacePreview | null>(null);
  // The source that was previewed: Add submits it, whatever the fields say.
  const [previewed, setPreviewed] = useState<MarketplaceSourceBody | null>(null);
  const [approved, setApproved] = useState(false);
  const [error, setError] = useState<MarketplaceErrorMessage | null>(null);

  const source = (): MarketplaceSourceBody => ({
    url: url.trim(),
    ...(ref.trim() === '' ? {} : { ref_name: ref.trim() }),
    ...(subdir.trim() === '' ? {} : { subdir: subdir.trim() }),
  });

  const previewing = useMutation({
    // The keys are made at the click, so an automatic retry of a call carries the same one.
    mutationFn: guardedMutationFn((input: { body: MarketplaceSourceBody; key: string }) =>
      previewMarketplace(api, input.body, input.key),
    ),
  });
  const adding = useMutation({
    mutationFn: guardedMutationFn((input: { body: MarketplaceAddBody; key: string }) =>
      addMarketplace(api, input.body, input.key),
    ),
    onSettled: () => {
      refreshAfterMarketplaceChange(api);
    },
  });
  const busy = previewing.isPending || adding.isPending;

  const runPreview = () => {
    if (url.trim() === '' || busy) return;
    setError(null);
    stepUp.dismiss();
    const body = source();
    previewing.mutate(
      { body, key: newIdempotencyKey() },
      {
        onSuccess: (result) => {
          setPreview(result);
          setPreviewed(body);
          setApproved(false);
        },
        onError: (e) => {
          if (stepUp.handle(e)) return;
          setError(marketplaceErrorMessage(e, 'read the marketplace'));
        },
      },
    );
  };
  const runAdd = () => {
    if (!preview || !previewed || !approved || busy) return;
    setError(null);
    const signed = preview.keys.length > 0;
    adding.mutate(
      {
        key: newIdempotencyKey(),
        body: {
          ...previewed,
          ...(signed
            ? { approved_fingerprints: preview.keys.map((k) => k.fingerprint) }
            : { accept_unsigned: true }),
        },
      },
      {
        onSuccess: () => {
          stepUp.dismiss();
          notify({ title: `${preview.name} added` });
          onClose();
        },
        onError: (e) => {
          if (stepUp.handle(e)) return;
          const message = marketplaceErrorMessage(e, 'add the marketplace');
          if (message.code === 'marketplace_keys_not_approved') setApproved(false);
          setError(message);
        },
      },
    );
  };
  const back = () => {
    setPreview(null);
    setPreviewed(null);
    setApproved(false);
    setError(null);
  };

  // The fields are read-only while the preview runs and after it: only Back edits them.
  const locked = preview !== null || previewing.isPending;
  const unsigned = preview !== null && preview.keys.length === 0;
  return (
    <Shell
      title="Add marketplace"
      description="A marketplace is a git repository with an index of plugins. Review who signs it first."
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          {preview ? (
            <>
              <Button onClick={back} disabled={busy}>
                Back
              </Button>
              <Button
                variant="primary"
                disabled={!approved || busy || write.disabled}
                onClick={runAdd}
              >
                Add marketplace
              </Button>
            </>
          ) : (
            <Button
              variant="primary"
              disabled={url.trim() === '' || busy || write.disabled}
              onClick={runPreview}
            >
              Preview
            </Button>
          )}
        </>
      }
    >
      {stepUp.prompt}
      {error && <RefusalNote error={error} />}
      <Field label="Git URL">
        {(id) => (
          <Input
            id={id}
            className="font-mono"
            value={url}
            disabled={locked}
            autoComplete="off"
            spellCheck={false}
            placeholder="https://git.plugins.example/acme-plugins"
            onChange={(event) => {
              setUrl(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                runPreview();
              }
            }}
          />
        )}
      </Field>
      <div className="grid grid-cols-2 gap-3">
        <Field label="Ref (optional)">
          {(id) => (
            <Input
              id={id}
              className="font-mono"
              value={ref}
              disabled={locked}
              spellCheck={false}
              placeholder="main"
              onChange={(event) => {
                setRef(event.target.value);
              }}
            />
          )}
        </Field>
        <Field label="Subfolder (optional)">
          {(id) => (
            <Input
              id={id}
              className="font-mono"
              value={subdir}
              disabled={locked}
              spellCheck={false}
              placeholder="marketplace"
              onChange={(event) => {
                setSubdir(event.target.value);
              }}
            />
          )}
        </Field>
      </div>
      {preview && (
        <section aria-label="Preview" className="flex flex-col gap-2">
          <Eyebrow>Preview</Eyebrow>
          <Facts
            items={[
              ['Name', preview.name],
              ['Owner', preview.owner?.name ?? '—'],
              [
                'Commit',
                <span key="c" className="font-mono">
                  {preview.index_commit.slice(0, 12)}
                </span>,
              ],
              ['Signed', unsigned ? 'No' : 'Yes, by the keys below'],
              ['Plugins', `${String(preview.plugins.length)} listed`],
            ]}
          />
          {unsigned ? (
            <>
              <Note tone="warn">
                <b>This index lists no signing keys.</b>
                <br />
                Nothing can be checked about who published it. Each version is pinned by commit and
                content hash only.
              </Note>
              <CheckRow checked={approved} onChange={setApproved}>
                Accept unsigned: versions are pinned by commit and hash only
              </CheckRow>
            </>
          ) : (
            <>
              <Eyebrow>Signing keys to approve</Eyebrow>
              <KeyList fingerprints={preview.keys.map((k) => k.fingerprint)} />
              <CheckRow checked={approved} onChange={setApproved}>
                I verified these fingerprints
              </CheckRow>
            </>
          )}
        </section>
      )}
    </Shell>
  );
}

/**
 * Refresh one marketplace. When its signing keys changed the server refuses with the new
 * fingerprints; the admin compares them with the approved ones and approves them to apply it.
 */
export function RefreshMarketplaceDialog({
  marketplace,
  onClose,
}: {
  marketplace: MarketplaceView;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const write = useWriteState();
  const [proposed, setProposed] = useState<string[] | null>(null);
  const [approved, setApproved] = useState(false);
  const [error, setError] = useState<MarketplaceErrorMessage | null>(null);

  const refreshing = useMutation({
    mutationFn: guardedMutationFn((input: { fingerprints: string[] | null; key: string }) =>
      refreshMarketplace(
        api,
        marketplace.id,
        input.fingerprints === null ? {} : { approved_fingerprints: input.fingerprints },
        input.key,
      ),
    ),
    onSettled: () => {
      refreshAfterMarketplaceChange(api);
    },
  });

  const keys = proposed !== null;
  const run = () => {
    if (refreshing.isPending || (keys && !approved)) return;
    setError(null);
    refreshing.mutate(
      { fingerprints: proposed, key: newIdempotencyKey() },
      {
        onSuccess: () => {
          stepUp.dismiss();
          notify({
            title: keys
              ? `${marketplace.name} refreshed with the new keys`
              : `${marketplace.name} refreshed`,
          });
          onClose();
        },
        onError: (e) => {
          if (stepUp.handle(e)) return;
          const message = marketplaceErrorMessage(e, 'refresh the marketplace');
          if (message.code === 'marketplace_keys_changed' && message.fingerprints.length > 0) {
            setProposed(message.fingerprints);
            setApproved(false);
            return;
          }
          setError(message);
        },
      },
    );
  };

  return (
    <Shell
      title={`Refresh ${marketplace.name}`}
      description={<span className="font-mono text-sm">{marketplace.url}</span>}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            disabled={(keys && !approved) || refreshing.isPending || write.disabled}
            onClick={run}
          >
            {keys ? 'Approve and refresh' : 'Refresh'}
          </Button>
        </>
      }
    >
      {stepUp.prompt}
      {error && <RefusalNote error={error} />}
      {proposed ? (
        <>
          <Note tone="warn">
            <b>The signing keys changed.</b>
            <br />
            The new index is signed by a key you approved before, and lists these keys instead.
            Nothing is applied until you approve them.
          </Note>
          <Eyebrow>Currently approved</Eyebrow>
          <KeyList old fingerprints={marketplace.keys.map((k) => k.fingerprint)} />
          <Eyebrow>New fingerprints</Eyebrow>
          <KeyList fingerprints={proposed} />
          <CheckRow checked={approved} onChange={setApproved}>
            I verified these fingerprints
          </CheckRow>
        </>
      ) : (
        <Note>
          {marketplace.trust === 'first-party'
            ? 'Refresh reads the list and checks it with the keys that are part of Wrapt.'
            : `Refresh re-reads the index and checks it with the stored keys.${
                marketplace.signed
                  ? ''
                  : ' This marketplace is unsigned, so only commits and hashes are checked.'
              }`}
        </Note>
      )}
    </Shell>
  );
}

/**
 * Remove forgets the marketplace's plugin list and approved keys. What still uses it is read when
 * the dialog opens: any plugin installed from it blocks the removal (removing a plugin moves it to
 * maintenance, which still blocks; only a purged plugin stops blocking). The server checks again.
 */
export function RemoveMarketplaceDialog({
  marketplace,
  busy,
  onConfirm,
  onClose,
}: {
  marketplace: MarketplaceView;
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const usage = useQuery(marketplaceUsageQuery(api, marketplace.id));
  const used = usage.data;
  // A failed refetch keeps the last good answer; only a settled, successful check allows Remove.
  const checked = usage.isSuccess && !usage.isFetching;
  const blockers = used?.plugins ?? [];
  const pending = used?.pending_builds ?? 0;
  return (
    <Shell
      title={`Remove ${marketplace.name}?`}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button
            className="border-bad bg-bad text-on-primary hover:border-bad hover:bg-bad"
            disabled={busy || !checked || used?.removable !== true}
            onClick={onConfirm}
          >
            Remove
          </Button>
        </>
      }
    >
      {usage.isPending && <Note>Checking what still uses this marketplace.</Note>}
      {usage.isError && (
        <Note tone="warn" alert>
          <b>We could not check what uses this marketplace.</b>
          <br />
          Remove stays off until the check succeeds.{' '}
          <Button
            size="sm"
            onClick={() => {
              void usage.refetch();
            }}
          >
            Retry
          </Button>
        </Note>
      )}
      {used && blockers.length > 0 && (
        <>
          <Note tone="warn" alert>
            <b>This marketplace cannot be removed yet.</b>
            <br />
            {blockers.length > 1 ? 'These plugins are' : 'This plugin is'} still installed from it.
            Remove each plugin, then purge it. Removing a plugin switches it to maintenance, which
            still blocks; only a purged plugin stops blocking.
          </Note>
          <Eyebrow>Blocking plugins</Eyebrow>
          <div className="flex flex-col gap-1.5">
            {blockers.map((b) => (
              <div
                key={b.plugin_id}
                className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-md"
              >
                <span className="min-w-0 flex-1">
                  <b>{b.name}</b>
                  <span className="font-mono text-2xs text-fg-3">
                    {` · ${b.plugin_id} ${b.version}`}
                  </span>
                </span>
                <span className={TAG}>{b.state}</span>
              </div>
            ))}
          </div>
        </>
      )}
      {used?.removable === true && (
        <Note>
          Its plugin list and approved keys are forgotten. You can add it again later.
          {pending > 0 && (
            <>
              <br />
              {`${String(pending)} waiting build ${pending > 1 ? 'requests are' : 'request is'} deleted with it.`}
            </>
          )}
        </Note>
      )}
    </Shell>
  );
}
