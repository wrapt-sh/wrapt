/**
 * The widget fixture module: ref prefix `WG`, kind `widget`, collection `widgets`, under the
 * `product` module id (ModuleId is a closed union); `appModulesWith` drops the real Product module
 * in its place. Test-only; the app ships no widget UI. Its
 * `persist` list allows the entity, the list and a `counters` aux query (the `no-store` one).
 */
import { entityQueryOptions, listQueryOptions, auxQueryOptions } from '@/data/bound-queries';
import { defineModule, type ModuleManifest } from '@/shell/sdk';
import { createWidgetsApi, type WidgetsApi } from './api';

/** Query options of the fixture module over a widgets API. */
export function createWidgetQueries(api: WidgetsApi) {
  return {
    entity: (ref: string) =>
      entityQueryOptions({ module: 'product', ref, fetch: (signal) => api.get(ref, signal) }),
    list: () =>
      listQueryOptions({
        module: 'product',
        collection: 'widgets',
        fetch: (signal) => api.list(signal),
      }),
    counters: () =>
      auxQueryOptions({
        module: 'product',
        name: 'counters',
        fetch: (signal) => api.counters(signal),
      }),
  };
}

export function createWidgetModule(api: WidgetsApi = createWidgetsApi()): ModuleManifest {
  const queries = createWidgetQueries(api);
  return defineModule({
    id: 'product',
    label: 'Widgets (fixture)',
    icon: 'product',
    basePath: '/product',
    nav: { placement: 'hidden', order: 999 },
    refs: [
      {
        prefix: 'WG',
        kind: 'widget',
        collection: 'widgets',
        route: (ref) => ({ to: '/product/widgets/$ref', params: { ref } }),
        entityQuery: queries.entity,
        ChipIcon: () => null,
      },
    ],
    persist: ['product.entity', 'product.list', 'product.aux.counters'],
  });
}

export const widgetApi: WidgetsApi = createWidgetsApi();
export const widgetModule: ModuleManifest = createWidgetModule(widgetApi);
