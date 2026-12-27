import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Drawer,
  DrawerBody,
  DrawerClose,
  DrawerContent,
  DrawerTitle,
  Icon,
  Menu,
  MenuContent,
  MenuItem,
  MenuTrigger,
  buttonVariants,
  cn,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { X } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useCurrentUser, usePluginEnabled } from '@/shell/sdk';
import {
  annotationQuery,
  archiveAnnotation,
  catalogMetricQuery,
  catalogMetricsQuery,
  impactQuery,
} from '../api';
import {
  RESTRICTED_LABEL,
  flagLabel,
  intervalText,
  statusText,
  whenText,
  windowText,
} from '../changes';
import { effectText, effectTone, valueText } from '../format';
import type { Annotation, Confounder, ImpactReadout } from '../types';
import { SourceText, TAG } from './ChangesParts';
import { AB_HREF } from './WhatMoved';
import { RefChip } from './RefChip';

const EYEBROW = 'text-2xs font-medium tracking-eyebrow text-fg-3 uppercase';
const TITLE = 'text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none';

/** The mockup's `.kv`: a muted key and its value, 130 px apart. */
function Facts({ items }: { items: readonly (readonly [string, ReactNode])[] }) {
  return (
    <dl className="m-0 grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px] max-[600px]:grid-cols-[110px_minmax(0,1fr)]">
      {items.map(([key, value]) => (
        <div key={key} className="contents">
          <dt className="text-fg-3">{key}</dt>
          <dd className="m-0 min-w-0">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The change's details and its readouts (PA-FR-43), opened by `?annotation=<id>` (ADR-0026). */
export function AnnotationDrawer({ id, onClose }: { id: string; onClose: () => void }) {
  const annotation = useQuery(annotationQuery(id));
  const a = annotation.data;
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DrawerContent aria-label={a ? (a.restricted ? RESTRICTED_LABEL : a.label) : 'Change'}>
        <div
          data-slot="drawer-header"
          className="flex items-center gap-2 border-b border-line px-4 py-3"
        >
          <span className="text-sm font-medium text-fg-3">Change</span>
          <span className="flex-1" />
          {a ? <ArchiveButton annotation={a} onDone={onClose} /> : null}
          <DrawerClose render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}>
            <Icon icon={X} />
          </DrawerClose>
        </div>
        <DrawerBody>
          {annotation.isPending ? (
            <p role="status" className="text-md text-fg-3">
              Loading
            </p>
          ) : a ? (
            <Details annotation={a} />
          ) : (
            <p role="alert" className="text-md text-bad-ink">
              {toApiError(annotation.error).kind === 'not_found'
                ? 'This change does not exist.'
                : 'The change could not be loaded.'}
            </p>
          )}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}

/** "Archive": a manual change, for its creator or an admin (D2). */
function ArchiveButton({ annotation, onDone }: { annotation: Annotation; onDone: () => void }) {
  const me = useCurrentUser();
  const [failed, setFailed] = useState(false);
  const archive = useMutation({
    mutationFn: () => archiveAnnotation(annotation.id),
    onSuccess: onDone,
    onError: () => {
      setFailed(true);
    },
  });
  const allowed =
    !annotation.restricted &&
    annotation.source === 'manual' &&
    !annotation.archived_at &&
    (me.role === 'admin' || annotation.created_by === me.id);
  if (!allowed) return null;
  return (
    <>
      {failed ? (
        <span role="alert" className="text-sm text-bad-ink">
          Not archived. Try again.
        </span>
      ) : null}
      <Button
        size="sm"
        variant="ghost"
        disabled={archive.isPending}
        onClick={() => {
          setFailed(false);
          archive.mutate();
        }}
      >
        Archive
      </Button>
    </>
  );
}

function Details({ annotation: a }: { annotation: Annotation }) {
  if (a.restricted)
    return (
      <>
        <DrawerTitle className={TITLE}>{RESTRICTED_LABEL}</DrawerTitle>
        <p className="text-md text-fg-3">You cannot see the source of this change.</p>
      </>
    );
  const scope = a.scope;
  const scopes: [string, readonly string[]][] = [
    ['Properties', scope.properties ?? []],
    ['Events', scope.events ?? []],
    ['Paths', scope.paths ?? []],
  ];
  const facts: [string, ReactNode][] = [
    ['Kind', <span className={TAG}>{a.kind}</span>],
    ['When', whenText(a)],
    ['Namespace', a.namespace ?? 'All'],
    ['Source', <SourceText annotation={a} />],
    ...(a.ref ? [['Ref', <RefChip refId={a.ref} />] as [string, ReactNode]] : []),
    ...scopes
      .filter(([, values]) => values.length > 0)
      .map(
        ([key, values]) =>
          [
            key,
            <span className="flex flex-wrap gap-1.5">
              {values.map((v) => (
                <span key={v} className={cn(TAG, 'font-mono text-[11.5px]')}>
                  {v}
                </span>
              ))}
            </span>,
          ] as [string, ReactNode],
      ),
  ];
  return (
    <>
      <DrawerTitle className={TITLE}>{a.label}</DrawerTitle>
      <Facts items={facts} />
      <Readouts annotationId={a.id} />
    </>
  );
}

function Readouts({ annotationId }: { annotationId: string }) {
  const queryClient = useQueryClient();
  const base = useQuery({
    ...impactQuery({ annotation_id: annotationId }),
    // A 409 says the readouts are off for everyone; asking again changes nothing.
    retry: (count, error) => toApiError(error).status !== 409 && count < 2,
  });
  const catalog = useQuery(catalogMetricsQuery());
  const [added, setAdded] = useState<ImpactReadout[]>([]);
  const [problem, setProblem] = useState<string>();
  const [busy, setBusy] = useState(false);

  if (base.isError && toApiError(base.error).problem?.reason === 'readouts_disabled') return null;

  const shown = [...(base.data?.items ?? []), ...added];
  const offered = (catalog.data?.items ?? []).filter(
    (m) => m.status === 'certified' && !shown.some((r) => r.metric_key === m.key),
  );

  const add = async (key: string): Promise<void> => {
    setProblem(undefined);
    setBusy(true);
    try {
      const result = await queryClient.query({
        ...impactQuery({ annotation_id: annotationId, metric_keys: [key] }),
        staleTime: 0,
      });
      setAdded((current) => [
        ...current,
        ...result.items.filter((r) => !current.some((c) => c.metric_key === r.metric_key)),
      ]);
    } catch (error) {
      const api = toApiError(error);
      setProblem(
        api.problem?.reason === 'metric_not_certified'
          ? 'This metric is not certified, so it has no readouts.'
          : api.kind === 'forbidden'
            ? 'You cannot read this metric.'
            : 'The readout could not be loaded. Try again.',
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <section aria-label="Readouts" className="flex flex-col gap-3">
      <div className="flex items-center gap-2">
        <h3 className={EYEBROW}>Effect on metrics</h3>
        <span className="flex-1" />
        <Menu>
          <MenuTrigger
            disabled={busy || offered.length === 0}
            className={buttonVariants({ size: 'sm' })}
          >
            Add metric
          </MenuTrigger>
          <MenuContent>
            {offered.map((m) => (
              <MenuItem
                key={m.key}
                onClick={() => {
                  void add(m.key);
                }}
              >
                {m.name}
              </MenuItem>
            ))}
          </MenuContent>
        </Menu>
      </div>
      {problem ? (
        <p role="alert" className="text-sm text-bad-ink">
          {problem}
        </p>
      ) : null}
      {base.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading
        </p>
      ) : base.isError ? (
        <p role="alert" className="text-md text-bad-ink">
          The readouts could not be loaded.
        </p>
      ) : shown.length === 0 ? (
        <p className="text-md text-fg-3">No readouts yet. Add a metric to see the effect.</p>
      ) : (
        shown.map((r) => <ReadoutBlock key={r.metric_key} readout={r} />)
      )}
    </section>
  );
}

function ReadoutBlock({ readout: r }: { readout: ImpactReadout }) {
  const metric = useQuery(catalogMetricQuery(r.metric_key));
  const name = metric.data?.name ?? (metric.isError ? 'Unavailable metric' : 'Loading metric');
  const format = metric.data?.spec.format ?? 'number';
  const text = intervalText(format, r);
  const tone =
    r.no_clear_change === true ? 'muted' : effectTone(metric.data?.direction, r.estimate ?? 0);
  const trend =
    r.trend_estimate != null ? `Trend-adjusted ${effectText(format, r.trend_estimate)}` : undefined;
  const flags = [
    ...new Set(
      [...r.flags.map(flagLabel), r.trend_disagrees ? 'trend disagrees' : undefined].filter(
        (f): f is string => f !== undefined,
      ),
    ),
  ];
  const worth = r.flags.includes('worth_ab_test');
  // The A/B screens belong to the A/B Tests plugin (PL7): with it off the hint is plain text.
  const abOn = usePluginEnabled('ab-tests');
  const facts: [string, ReactNode][] = [
    ['Method', r.method],
    ['Status', <span className={TAG}>{statusText(r.status)}</span>],
    ...(r.n_pre != null && r.n_post != null
      ? [
          ['Buckets with data', `${String(r.n_pre)} pre / ${String(r.n_post)} post`] as [
            string,
            ReactNode,
          ],
        ]
      : []),
    ...(r.pre
      ? [
          [
            'Pre window',
            `${windowText(r.pre.from, r.pre.to)} · ${valueText(format, r.pre.value)}`,
          ] as [string, ReactNode],
        ]
      : []),
    ...(r.post
      ? [
          [
            'Post window',
            `${windowText(r.post.from, r.post.to)} · ${valueText(format, r.post.value)}`,
          ] as [string, ReactNode],
        ]
      : []),
  ];
  return (
    <div
      role="group"
      aria-label={name}
      className="flex flex-col gap-2.5 rounded-lg border border-line bg-surface p-3.5"
    >
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h4 className="text-[13px] font-semibold">{name}</h4>
        {text ? (
          <b
            className={cn(
              'text-[13px] font-semibold tabular-nums',
              tone === 'good' && 'text-good-ink',
              tone === 'bad' && 'text-bad-ink',
              tone === 'muted' && 'text-fg-2',
            )}
          >
            {text}
          </b>
        ) : null}
        {text && r.no_clear_change === true ? (
          <span className="text-[12px] text-fg-3">no clear change</span>
        ) : null}
      </div>
      {trend ? <p className="text-[12.5px] text-fg-2">{trend}</p> : null}
      <Facts items={facts} />
      {flags.length > 0 || worth ? (
        <div className="flex flex-wrap items-center gap-1.5">
          {flags.map((f) => (
            <span key={f} className={TAG}>
              {f}
            </span>
          ))}
          {worth ? (
            abOn ? (
              <a href={AB_HREF} className="text-[12.5px] text-accent-ink hover:underline">
                Worth an A/B test
              </a>
            ) : (
              <span className="text-[12.5px] text-fg-3">Worth an A/B test</span>
            )
          ) : null}
        </div>
      ) : null}
      {r.confounders.length > 0 ? (
        <div className="flex flex-col gap-1.5">
          <span className="text-[12px] text-fg-3">Overlapping changes</span>
          <ul aria-label="Overlapping changes" className="m-0 flex list-none flex-wrap gap-1.5 p-0">
            {r.confounders.map((c) => (
              <ConfounderItem key={c.annotation_id} confounder={c} />
            ))}
          </ul>
        </div>
      ) : null}
    </div>
  );
}

function ConfounderItem({ confounder: c }: { confounder: Confounder }) {
  return (
    <li className="inline-flex min-w-0 items-center gap-1.5 text-[12.5px] text-fg-2">
      {c.restricted ? (
        RESTRICTED_LABEL
      ) : (
        <>
          {c.ref ? <RefChip refId={c.ref} /> : null}
          <span className="truncate">{c.label}</span>
        </>
      )}
    </li>
  );
}
