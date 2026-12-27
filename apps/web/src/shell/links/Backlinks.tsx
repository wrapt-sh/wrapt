import { Button } from '@wrapt/ui';
// Router context, not `@/shell/services`: that module imports the registry, which imports the SDK
// that lazily loads this file (a dependency cycle).
import { useRouter } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
import { useId, useMemo } from 'react';
import { EntityChip, type EntityChipState } from '../entity/EntityChip';
import { EntityRow } from '../entity/EntityRow';
import { LINKS_MAX, linksQuery, type LinkItem } from './api';

export interface BacklinksProps {
  /** The ref whose incoming links are shown, for example `N-4`. */
  subject: string;
  /** Only these link kinds (`attached`, `mentions`, …); all when absent. */
  kinds?: readonly string[] | undefined;
  /** Only other ends with this key prefix, for example `T` for tasks. */
  prefix?: string | undefined;
  /** The section heading. */
  title: string;
  /** Shown when no link is left after filtering. */
  emptyText: string;
  /**
   * `grouped` (default): a sub-heading per link kind. `flat`: one wrapping row of chips, attached
   * first, then mentions, and the title as a small uppercase label (the Notes page footer).
   * `rows`: two-line rows in the same order for a list that has its own heading (a task's Links);
   * the title only names the region, and nothing is drawn without a link.
   */
  variant?: 'grouped' | 'flat' | 'rows';
}

const KIND_ORDER = ['attached', 'mentions'];

function kindRank(kind: string): number {
  const i = KIND_ORDER.indexOf(kind);
  return i === -1 ? KIND_ORDER.length : i;
}

function kindLabel(kind: string): string {
  const text = kind.replaceAll('_', ' ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function keyPrefix(ref: string): string {
  const dash = ref.indexOf('-');
  return dash === -1 ? ref : ref.slice(0, dash);
}

function chipState(state: LinkItem['other']['state']): EntityChipState {
  return state === 'active' || state === 'archived' ? state : 'deleted';
}

interface Section {
  kind: string;
  items: LinkItem[];
}

/**
 * The incoming links of a subject (contract C1/ADR-0008): "attached" first, then "mentions", then
 * the other kinds; inside a kind sorted by entity type. All views of one subject share the
 * canonical links query, which realtime refetches on `graph.link.*` and drops on revocation.
 */
export function Backlinks({
  subject,
  kinds,
  prefix,
  title,
  emptyText,
  variant = 'grouped',
}: BacklinksProps) {
  const headingId = useId();
  const { api } = useRouter().options.context.shell;
  const query = useQuery(linksQuery(api, subject));
  const kindsKey = kinds?.join('\u0000');
  const sections = useMemo<Section[]>(() => {
    const wanted = kindsKey === undefined ? undefined : new Set(kindsKey.split('\u0000'));
    const byKind = new Map<string, LinkItem[]>();
    for (const group of query.data?.groups ?? []) {
      if (wanted && !wanted.has(group.kind)) continue;
      for (const item of group.items) {
        if (prefix !== undefined && keyPrefix(item.other.ref) !== prefix) continue;
        const list = byKind.get(group.kind) ?? [];
        list.push(item);
        byKind.set(group.kind, list);
      }
    }
    return [...byKind.entries()]
      .map(([kind, items]) => ({
        kind,
        items: items
          .map((item, index) => ({ item, index }))
          .sort(
            (a, b) =>
              a.item.other.entity_type.localeCompare(b.item.other.entity_type) || a.index - b.index,
          )
          .map((e) => e.item),
      }))
      .sort((a, b) => kindRank(a.kind) - kindRank(b.kind) || a.kind.localeCompare(b.kind));
  }, [query.data, kindsKey, prefix]);

  const flat = variant === 'flat';
  const rows = variant === 'rows';
  const flatItems = flat || rows ? sections.flatMap((section) => section.items) : [];
  if (rows && query.isSuccess) {
    if (flatItems.length === 0) return null;
    return (
      <section aria-label={title} className="flex flex-col gap-px text-fg">
        <ul className="flex flex-col gap-px">
          {flatItems.map(({ link_id, other }) => {
            const state = chipState(other.state);
            const kind = `${kindLabel(other.entity_type)} · ${other.ref}`;
            return (
              <li key={link_id}>
                <EntityRow
                  refId={other.ref}
                  meta={state === 'active' ? kind : `${kind} · ${state}`}
                  title={state === 'active' || state === 'archived' ? other.title : other.ref}
                />
              </li>
            );
          })}
        </ul>
        {query.data.truncated && (
          <p className="py-1 text-sm text-fg-2">Showing the first {LINKS_MAX} links</p>
        )}
      </section>
    );
  }
  return (
    <section
      aria-labelledby={headingId}
      className={
        rows
          ? 'text-fg'
          : flat
            ? 'flex flex-col gap-2 border-t border-line pt-4 text-fg'
            : 'mt-4 text-fg'
      }
    >
      <h2
        id={headingId}
        className={
          rows
            ? 'sr-only'
            : flat
              ? 'text-2xs font-medium tracking-eyebrow text-fg-3 uppercase'
              : 'mb-2 text-lg font-semibold'
        }
      >
        {title}
      </h2>
      {query.isError ? (
        <div role="alert" className="space-y-2 py-2">
          <p className="text-md text-fg-2">Could not load links</p>
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : query.isPending ? (
        <p role="status" className="py-2 text-sm text-fg-2">
          Loading links…
        </p>
      ) : (
        <>
          {sections.length === 0 ? (
            <p className={flat ? 'text-md text-fg-3' : 'py-2 text-md text-fg-2'}>{emptyText}</p>
          ) : flat ? (
            <ul className="flex flex-wrap gap-1.5">
              {flatItems.map((item) => (
                <li key={item.link_id}>
                  <EntityChip
                    refId={item.other.ref}
                    title={item.other.title}
                    state={chipState(item.other.state)}
                  />
                </li>
              ))}
            </ul>
          ) : (
            sections.map((section) => (
              <div key={section.kind} className="mb-3">
                <h3 className="mb-1 text-sm font-medium text-fg-2">{kindLabel(section.kind)}</h3>
                <ul className="flex flex-wrap gap-1.5">
                  {section.items.map((item) => (
                    <li key={item.link_id}>
                      <EntityChip
                        refId={item.other.ref}
                        title={item.other.title}
                        state={chipState(item.other.state)}
                      />
                    </li>
                  ))}
                </ul>
              </div>
            ))
          )}
          {query.data.truncated && (
            <p className="py-1 text-sm text-fg-2">Showing the first {LINKS_MAX} links</p>
          )}
        </>
      )}
    </section>
  );
}
