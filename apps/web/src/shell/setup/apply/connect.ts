import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import {
  connectAiAccount,
  CREDENTIAL_TYPE,
  fetchPoolBuckets,
  type BucketProvider,
  type PoolBucket,
} from '../panel-api';
import type { CredentialAccount } from '../plan/plan';
import { StepFailure } from './failure';

export const LOGIN_LOST =
  'The page was reloaded before Wrapt could save this login. Paste it again.';
export const NOT_ACCEPTED = 'The provider did not accept that credential.';

/** The provider of the seat pool behind each account; the API keys are OpenCode's (ADR-0118). */
const PROVIDER: Record<CredentialAccount, BucketProvider> = {
  claude: 'anthropic',
  codex: 'openai',
  'opencode-anthropic': 'anthropic_api',
  'opencode-openai': 'openai_api',
};

/** A credential that works: the check passed and the account is not cooling off or off. */
export const usable = (bucket: PoolBucket): boolean =>
  bucket.credential != null && (bucket.status === 'ok' || bucket.status === 'cooling');

/**
 * Connects one AI login for the bootstrap's user (bucket, credential, `:check`): as their own
 * account, or as a seat of the organisation when the company pays. Read first: an account that
 * already works is left as it is, and a bucket an earlier try made is used again. An empty
 * `secret` is a login that a reload lost: it is asked for again, unless the account works.
 */
export async function connectCredential(
  api: PlatformApi,
  holderId: string,
  account: CredentialAccount,
  secret: string,
  sharing: 'personal' | 'org_seat',
): Promise<void> {
  const provider = PROVIDER[account];
  const held = unwrap(await fetchPoolBuckets(api)).filter(
    (b) => b.provider === provider && b.sharing === sharing && b.holder_id === holderId,
  );
  if (held.some(usable)) return;
  if (secret === '') throw new StepFailure(LOGIN_LOST, 'credential');
  const bucket = await connectAiAccount(api, {
    provider,
    holderId,
    sharing,
    credential: { type: CREDENTIAL_TYPE[provider], secret },
    bucketId: held[0]?.id,
  });
  if (!usable(bucket)) {
    // An account with a problem of its own (no credits) works again with the same login; another
    // login may be what it needs, so the field is there for both.
    throw new StepFailure(
      bucket.last_error ??
        (bucket.status === 'unhealthy'
          ? NOT_ACCEPTED
          : 'The check did not confirm the credential.'),
      'credential',
    );
  }
}
