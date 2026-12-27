import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { unwrap } from '@wrapt/api-client/query';
import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import type { PlatformApi } from '@/data/api';
import { refBasePlugin, refPlugin } from '../plugins/ref-plugins';
import { unavailableRef, type RefResolver, type ResolvedRef } from './types';

/** The server's answer in the SPA's type: `null` markers of absent members become absent fields. */
function fromServer(
  dto: ResolvedRefDto & {
    project?: ResolvedRef['project'] | null;
    shared_projects?: ResolvedRef['shared_projects'];
  },
): ResolvedRef {
  if (dto.state === 'unavailable') return unavailableRef(dto.ref);
  return {
    ref: dto.ref,
    canonical_ref: dto.canonical_ref,
    id: dto.id,
    module: dto.module,
    entity_type: dto.entity_type,
    title: dto.title,
    chip_state: dto.chip_state,
    state: dto.state,
    url: dto.url,
    ...(dto.redirected_from ? { redirected_from: dto.redirected_from } : {}),
    ...(dto.project ? { project: dto.project } : {}),
    ...(dto.shared_projects?.length ? { shared_projects: dto.shared_projects } : {}),
  };
}

/**
 * The real resolver (plan D25): `GET /api/v1/refs/{ref}` through the app's API. The ref goes in
 * the path percent-encoded (a `/` inside it too) and without its anchor; a `404` or text that is
 * no reference is `unavailable`, which the server answers for unknown and invisible refs alike
 * (ADR-0008). Any other failure is an `ApiError` for the caller's error view.
 */
export function createHttpRefResolver(
  api: Pick<PlatformApi, 'request'>,
  /** Whether a plugin is known not to be enabled; a ref of such a plugin is not fetched (PL7). */
  pluginOff: (plugin: string) => boolean = () => false,
): RefResolver {
  return {
    async resolve(input, options) {
      const parsed = parseRef(input);
      if (!parsed.ok) return unavailableRef(input);
      const ref = refIdentity(parsed.value);
      // A MET ref with Product Analytics off: no request, as for a ref nobody may see.
      const plugin = refPlugin(ref);
      const base = refBasePlugin(ref);
      if ((plugin !== undefined && pluginOff(plugin)) || (base !== undefined && pluginOff(base))) {
        return unavailableRef(ref);
      }
      const result = await api.request<ResolvedRefDto>('GET', '/api/v1/refs/{ref}', {
        pathParams: { ref },
        signal: options?.signal,
      });
      if (result.response.status === 404) return unavailableRef(ref);
      // A failure goes the way of every other call: an ApiError.
      return fromServer(unwrap(result));
    },
  };
}
