import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
  SegmentedControl,
} from '@wrapt/ui';
import { useInfiniteQuery, useMutation, useQuery } from '@tanstack/react-query';
import { Fragment, useState, type ReactNode } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { ModelLink } from '@/shell/frame/ModelLink';
import { panelPath } from '@/shell/plugins/panel/panels';
import { useShellServices } from '@/shell/services';
import { formatDateTime } from '@/shell/settings/format';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { Facts, Table } from '../system/shared';
import { ConfirmDialog } from './ConfirmDialog';
import { Note, TAG } from './marketplace-ui';
import type { PluginRow } from './model';
import {
  DELIVERIES_KEY,
  deliveriesQuery,
  refreshTools,
  retryDelivery,
  rotateCredentials,
  serviceQuery,
  type ServiceCredentials,
  type ServiceToolsView,
} from './service-api';
import {
  DELIVERY_FILTERS,
  deliveryPill,
  endpointHost,
  healthPill,
  toolLabel,
  warningLines,
  type DeliveryFilter,
} from './service-model';

function Block({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h3 className="text-sm font-medium text-fg-3">{title}</h3>
      {children}
    </section>
  );
}

/** A mono label: an event type, a tool, a data class (mockup `.tag`). */
function Tag({ children }: { children: ReactNode }) {
  return <span className={`${TAG} font-mono`}>{children}</span>;
}

function Tags({ items, none }: { items: readonly string[]; none: string }) {
  if (items.length === 0) return <p className="text-sm text-fg-3">{none}</p>;
  return (
    <ul className="flex flex-wrap gap-1.5">
      {items.map((item) => (
        <li key={item}>
          <Tag>{item}</Tag>
        </li>
      ))}
    </ul>
  );
}

function WarnNote({ children }: { children: ReactNode }) {
  return (
    <Note tone="warn" alert>
      {children}
    </Note>
  );
}

/** One secret of the one-time reveal, with Copy. */
function Secret({ label, value }: { label: string; value: string }) {
  const [copied, setCopied] = useState<'yes' | 'no' | null>(null);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied('yes');
    } catch {
      setCopied('no');
    }
  };
  return (
    <div className="flex flex-col gap-1">
      <span className="text-sm font-medium text-fg-2">{label}</span>
      <div className="flex items-center gap-2 rounded-md border border-line bg-sunken px-2.5 py-2">
        <span className="min-w-0 grow font-mono text-sm break-all">{value}</span>
        <Button
          size="sm"
          onClick={() => {
            void copy();
          }}
        >
          Copy
        </Button>
      </div>
      <span role="status" className="text-sm text-fg-2">
        {copied === 'yes' && 'Copied.'}
        {copied === 'no' && 'Copying is not available here. Select the value and copy it.'}
      </span>
    </div>
  );
}

/** The one-time reveal. The values live in the caller's state and are gone when this closes. */
function CredentialsDialog({
  name,
  credentials,
  onClose,
}: {
  name: string;
  credentials: ServiceCredentials;
  onClose: () => void;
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
          <DialogTitle>New credentials for {name}</DialogTitle>
          <span className="text-sm text-fg-3">Shown once</span>
        </DialogHeader>
        <DialogBody>
          <WarnNote>
            Copy both now: they cannot be read again. The old token and secret stopped working.
          </WarnNote>
          <Secret label="Plugin token" value={credentials.token} />
          <Secret label="Signing secret" value={credentials.signing_secret} />
        </DialogBody>
        <DialogFooter>
          <Button variant="primary" onClick={onClose}>
            Done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * The Service section of a service plugin's drawer (PL8-2, D6; mockup `plgServiceSection`):
 * endpoint, health with the last check, credentials rotation with a one-time reveal, deliveries
 * with a status filter and Retry on dead ones, the events, the data collections and the tools
 * with Refresh. Admin only, because the drawer is. Nothing here is optimistic: a change runs,
 * then the list is read again.
 */
export function ServiceSection({ plugin }: { plugin: PluginRow }) {
  const { api } = useShellServices();
  const write = useWriteState();
  const stepUp = useStepUp();
  const query = useQuery(serviceQuery(api, plugin.id));
  const [filter, setFilter] = useState<DeliveryFilter>('all');
  const deliveries = useInfiniteQuery(
    deliveriesQuery(api, plugin.id, filter === 'all' ? undefined : filter),
  );
  const [asking, setAsking] = useState(false);
  const [revealed, setRevealed] = useState<ServiceCredentials | null>(null);
  const [refreshed, setRefreshed] = useState<ServiceToolsView | null>(null);
  const [failure, setFailure] = useState<string | null>(null);

  // The answer holds the token and secret: drop the mutation as soon as it settles (`gcTime: 0`)
  // and reset it when the reveal closes, so the shared mutation cache never keeps them.
  const rotate = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((key: string) => rotateCredentials(api, plugin.id, key)),
  });
  const refresh = useMutation({
    mutationFn: guardedMutationFn((key: string) => refreshTools(api, plugin.id, key)),
  });
  const retry = useMutation({
    mutationFn: guardedMutationFn((vars: { delivery: string; key: string }) =>
      retryDelivery(api, plugin.id, vars.delivery, vars.key),
    ),
    onSettled: () => {
      void invalidateQueries({ queryKey: DELIVERIES_KEY });
    },
  });

  if (query.isPending) return <LoadingState label="Loading service details" />;
  if (query.isError) {
    return (
      <ErrorState
        title="Couldn't load the service details"
        onRetry={() => {
          void query.refetch();
        }}
      >
        Check your connection and try again.
      </ErrorState>
    );
  }

  const view = query.data;
  const busy = write.disabled || rotate.isPending || refresh.isPending || retry.isPending;
  const health = healthPill(view.status, view.last_error);
  const host = view.endpoint ? endpointHost(view.endpoint) : null;
  const tools = (refreshed?.tools ?? view.tools).map((tool) => toolLabel(plugin.id, tool));
  const warnings = warningLines(refreshed ? refreshed.warnings : view.warnings);
  const rows = deliveries.data?.pages.flatMap((page) => page.items) ?? [];

  const onRotate = () => {
    setFailure(null);
    rotate.mutate(newIdempotencyKey(), {
      onSuccess: (credentials) => {
        setAsking(false);
        stepUp.dismiss();
        // The answer is read once: keep it in this component only, not in the mutation's result.
        rotate.reset();
        if (credentials === null) {
          setFailure('The server did not return new credentials. Try again.');
          return;
        }
        setRevealed(credentials);
      },
      onError: (error) => {
        setAsking(false);
        if (stepUp.handle(error)) return;
        setFailure('Could not rotate the credentials. Nothing changed.');
      },
    });
  };
  const onRefresh = () => {
    setFailure(null);
    refresh.mutate(newIdempotencyKey(), {
      onSuccess: (result) => {
        setRefreshed(result);
        notify({ title: host ? `Tools refreshed from ${host}` : 'Tools refreshed' });
      },
      onError: () => {
        setFailure('Could not refresh the tools. The service did not answer.');
      },
    });
  };
  const onRetry = (delivery: string) => {
    setFailure(null);
    retry.mutate(
      { delivery, key: newIdempotencyKey() },
      {
        onSuccess: () => {
          notify({ title: 'Delivery queued for retry' });
        },
        onError: () => {
          setFailure('Could not retry the delivery.');
        },
      },
    );
  };

  return (
    <>
      <Block title="Service">
        <Facts
          items={[
            [
              'Endpoint',
              <span key="e" className="font-mono text-sm break-all">
                {view.endpoint ?? 'Not set'}
              </span>,
            ],
            [
              'Health',
              <span key="h" className="flex flex-wrap items-center gap-2">
                <Pill variant={health.variant}>{health.label}</Pill>
                <span className="text-sm text-fg-3">
                  {view.checked_at ? `Checked ${formatDateTime(view.checked_at)}` : 'Never checked'}
                </span>
              </span>,
            ],
            [
              'Credentials',
              <span key="c" className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={() => {
                    setFailure(null);
                    stepUp.dismiss();
                    setAsking(true);
                  }}
                >
                  Rotate credentials
                </Button>
                <span className="text-sm text-fg-3">Token and signing secret</span>
              </span>,
            ],
          ]}
        />
        {stepUp.prompt}
        {failure && <WarnNote>{failure}</WarnNote>}
        {warnings.map((line) => (
          <WarnNote key={line}>{line}</WarnNote>
        ))}
        {view.panels.length > 0 && (
          <p className="text-sm text-fg-3">
            Panels:{' '}
            {view.panels.map((panel, index) => (
              <Fragment key={panel.id}>
                {index > 0 && ', '}
                <ModelLink
                  to={panelPath({ plugin: plugin.id, id: panel.id })}
                  current={false}
                  className="text-accent-ink underline"
                >
                  {panel.title}
                </ModelLink>
              </Fragment>
            ))}
          </p>
        )}
      </Block>
      <Block title="Deliveries">
        <SegmentedControl<DeliveryFilter>
          label="Filter deliveries"
          value={filter}
          onValueChange={setFilter}
          options={DELIVERY_FILTERS.map(({ value, label }) => ({ value, label }))}
        />
        {deliveries.isPending && <LoadingState label="Loading deliveries" />}
        {deliveries.isError && (
          <ErrorState
            title="Couldn't load deliveries"
            onRetry={() => {
              void deliveries.refetch();
            }}
          />
        )}
        {deliveries.data && rows.length === 0 && (
          <p className="text-sm text-fg-3">
            {filter === 'all' ? 'No deliveries yet.' : `No delivery is ${filter}.`}
          </p>
        )}
        {rows.length > 0 && (
          <Table label="Deliveries" columns={['Event', 'Status', 'Tries', 'When', '']}>
            {rows.map((d) => {
              const pill = deliveryPill(d.status);
              return (
                <tr key={d.id}>
                  <td>
                    <div className="font-mono text-sm">{d.event_type}</div>
                    {d.last_error && <div className="text-sm text-fg-3">{d.last_error}</div>}
                  </td>
                  <td>
                    <Pill variant={pill.variant}>{pill.label}</Pill>
                  </td>
                  <td className="font-mono">{d.attempts}</td>
                  <td className="text-fg-3">{formatDateTime(d.created_at)}</td>
                  <td className="text-right">
                    {d.status === 'dead' && (
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => {
                          onRetry(d.id);
                        }}
                      >
                        Retry
                      </Button>
                    )}
                  </td>
                </tr>
              );
            })}
          </Table>
        )}
        {deliveries.hasNextPage && (
          <div>
            <Button
              size="sm"
              disabled={deliveries.isFetchingNextPage}
              onClick={() => {
                void deliveries.fetchNextPage();
              }}
            >
              Load more
            </Button>
          </div>
        )}
      </Block>
      <Block title="Events">
        <p className="text-sm text-fg-3">Publishes</p>
        <Tags items={view.events_publish} none="Nothing" />
        <p className="text-sm text-fg-3">Consumes</p>
        <Tags items={view.events_consume} none="Nothing" />
      </Block>
      <Block title="Data collections">
        {view.data_collections.length === 0 ? (
          <p className="text-sm text-fg-3">None</p>
        ) : (
          <ul className="flex flex-col gap-1.5">
            {view.data_collections.map((c) => (
              <li key={c.name} className="flex items-center gap-2">
                <span className="min-w-0 grow font-mono text-sm">{c.name}</span>
                <Tag>{c.data_class}</Tag>
              </li>
            ))}
          </ul>
        )}
      </Block>
      <Block title="Tools">
        <Tags items={tools} none="No tools" />
        <div>
          <Button size="sm" disabled={busy} onClick={onRefresh}>
            Refresh tools
          </Button>
        </div>
      </Block>
      {asking && (
        <ConfirmDialog
          title={`Rotate credentials for ${plugin.name}?`}
          description="A new token and signing secret are issued and shown once. The service stops being accepted until you give it the new ones, and pending deliveries wait."
          confirmLabel="Rotate"
          busy={rotate.isPending || write.disabled}
          onConfirm={onRotate}
          onClose={() => {
            setAsking(false);
          }}
        />
      )}
      {revealed && (
        <CredentialsDialog
          name={plugin.name}
          credentials={revealed}
          onClose={() => {
            rotate.reset();
            setRevealed(null);
          }}
        />
      )}
    </>
  );
}
