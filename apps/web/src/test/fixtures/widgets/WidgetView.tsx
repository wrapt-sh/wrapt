/** Fixture views over the widget module: a detail view with a rename form, and a list. */
import { useEntity } from '@/data/entity';
import { useOptimisticPatch } from '@/data/optimistic';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { createWidgetQueries } from './module';
import { widgetApi } from './module';
import type { Widget } from './types';

const queries = createWidgetQueries(widgetApi);

/** The widget's title and status, and a form that renames it through `useOptimisticPatch`. */
export function WidgetView({ wgRef }: { wgRef: string }): ReactNode {
  const entity = useEntity(wgRef);
  const patch = useOptimisticPatch<Widget>(wgRef, {
    module: 'product',
    collection: 'widgets',
    patch: (body, ctx) =>
      widgetApi.patch(wgRef, body, { idempotencyKey: ctx.idempotencyKey, ifMatch: ctx.ifMatch }),
  });
  const [title, setTitle] = useState('');
  const widget = entity.data as Widget | undefined;
  return (
    <section aria-label={`Widget ${wgRef}`}>
      <h2 data-testid={`title-${wgRef}`}>{widget?.title ?? 'No widget'}</h2>
      <p data-testid={`status-${wgRef}`}>{widget?.status ?? ''}</p>
      <p data-testid={`version-${wgRef}`}>{widget === undefined ? '' : String(widget.version)}</p>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          patch.mutate({ title });
        }}
      >
        <input
          aria-label={`New title for ${wgRef}`}
          value={title}
          onChange={(e) => {
            setTitle(e.target.value);
          }}
        />
        <button type="submit">Rename {wgRef}</button>
      </form>
    </section>
  );
}

/** `GET /api/v1/widgets` as a list of titles. */
export function WidgetList(): ReactNode {
  const list = useQuery(queries.list());
  const items = (list.data as { items?: Widget[] } | undefined)?.items ?? [];
  return (
    <ul aria-label="Widgets">
      {items.map((w) => (
        <li key={w.key} data-testid={`row-${w.key}`}>
          {w.title} ({w.status})
        </li>
      ))}
    </ul>
  );
}

/** The `no-store` aux query, to read it into the cache. */
export function WidgetCounters(): ReactNode {
  const counters = useQuery(queries.counters());
  return (
    <p data-testid="counters">{counters.data === undefined ? '' : String(counters.data.total)}</p>
  );
}
