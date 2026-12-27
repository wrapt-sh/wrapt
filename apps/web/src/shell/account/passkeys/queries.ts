import { auxQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { listPasskeysResult, type PasskeyList } from './passkey-api';

/**
 * The caller's passkeys and whether the method is on (`GET /api/v1/me/passkeys`), shared by
 * Settings > Passkeys and the passkeys row of My account (OS6g-2 seam). A leaf module: it imports
 * only the data layer and the passkey calls, never the module registry.
 */
export const passkeysQuery = (api: PlatformApi) =>
  auxQueryOptions<PasskeyList>({
    module: 'shell',
    name: 'passkeys',
    fetch: (signal) => listPasskeysResult(api, signal),
  });
