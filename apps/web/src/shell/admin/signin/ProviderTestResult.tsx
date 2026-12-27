import { Button, Icon, Pill } from '@wrapt/ui';
import { Check, Copy, X } from 'lucide-react';
import { notify } from '@/data/notify';
import { copyText } from '../invites/copy';
import { Dsec } from '../plugins/marketplace-ui';
import type { ProviderTestCheck, ProviderTestResult as Result } from './api';

/** The four checks in the order the server runs them, with the mockup's labels (`AA_CHECKS`). */
const LABELS: readonly (readonly [string, string])[] = [
  ['discovery', 'Discovery document'],
  ['issuer', 'Issuer matches'],
  ['endpoints', 'Authorization and token endpoints'],
  ['jwks', 'Signing keys'],
];

/** One plain sentence per closed failure code; the server never sends remote text. */
const REASONS: Readonly<Partial<Record<string, string>>> = {
  unreachable: 'The address could not be reached.',
  timeout: 'The address did not answer in time.',
  not_found: 'The address answered, but there is no document there.',
  bad_status: 'The address answered with an error or sent us somewhere else.',
  not_json: 'The address did not answer with a JSON document.',
  too_large: 'The document is larger than a sign-in will read.',
  issuer_mismatch: 'The document names a different issuer than the one configured.',
  missing_authorization_endpoint: 'The document has no authorization endpoint.',
  missing_token_endpoint: 'The document has no token endpoint.',
  missing_jwks_uri: 'The document does not say where its signing keys are.',
  jwks_unreachable: 'The signing keys could not be fetched.',
  no_usable_key: 'The key set has no key a sign-in can use.',
};

const reasonOf = (code: string | null | undefined): string =>
  (code !== undefined && code !== null ? REASONS[code] : undefined) ?? 'This check failed.';

const MARK = 'inline-grid size-[22px] flex-none place-items-center rounded-full border';

function Mark({ status }: { status: string }) {
  if (status === 'pass')
    return (
      <span aria-hidden="true" className={`${MARK} border-good bg-good text-on-glyph`}>
        <Icon icon={Check} size={12} />
      </span>
    );
  if (status === 'fail')
    return (
      <span aria-hidden="true" className={`${MARK} border-bad bg-bad text-on-glyph`}>
        <Icon icon={X} size={12} />
      </span>
    );
  return (
    <span aria-hidden="true" className={`${MARK} border-line-2 text-[11.5px] text-fg-2`}>
      –
    </span>
  );
}

/**
 * The outcome of a provider test (mockup `aaTestResult`): an overall pill, the four checks with a
 * mark and, for a failed one, why in plain words, and the redirect URI to add at the provider.
 * Names, never ids; the issuer URL is not repeated.
 */
export function ProviderTestResult({ result }: { result: Result }) {
  const byId = new Map<string, ProviderTestCheck>(result.checks.map((c) => [c.id, c]));
  const ok = result.ok;
  const redirect = result.redirect_uri;
  return (
    <div role="status">
      <Dsec title="Test">
        <div>
          <Pill variant={ok ? 'run' : 'idle'}>{ok ? 'All checks passed' : 'A check failed'}</Pill>
        </div>
        <div>
          {LABELS.map(([id, label]) => {
            const check = byId.get(id);
            const status = check?.status ?? 'skipped';
            return (
              <div
                key={id}
                data-check={id}
                className="flex items-center gap-2.5 border-b border-line py-2 text-[13px] last:border-b-0"
              >
                <Mark status={status} />
                <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <b className="font-medium">{label}</b>
                  {status === 'fail' && (
                    <span className="text-[12px] text-fg-2">{reasonOf(check?.code)}</span>
                  )}
                </div>
                {status === 'skipped' && <span className="text-[12px] text-fg-3">Not run</span>}
              </div>
            );
          })}
        </div>
        {redirect !== null && (
          <div className="flex flex-col gap-1.5">
            <span className="text-sm font-medium">Redirect URI</span>
            <div className="flex flex-wrap items-center gap-2 rounded-[8px] border border-line bg-surface px-3 py-2.5">
              <code className="min-w-0 flex-1 overflow-x-auto font-mono text-[12px] whitespace-nowrap text-fg">
                {redirect}
              </code>
              <Button
                size="sm"
                onClick={() => {
                  void copyText(redirect).then((copied) => {
                    notify({ title: copied ? 'Redirect URI copied' : "Couldn't copy the address" });
                  });
                }}
              >
                <Icon icon={Copy} size={13} />
                Copy
              </Button>
            </div>
            <span className="text-[12px] text-fg-3">
              Add this to the provider&apos;s allowed redirect addresses. The test only reads public
              documents: it does not sign anyone in and never sends the client secret.
            </span>
          </div>
        )}
      </Dsec>
    </div>
  );
}
