import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Icon,
  Input,
  SegmentedControl,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  type SegmentedOption,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { X } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useAccountRequired } from '@/shell/account/use-account-required';
import type { StepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import {
  patchSignup,
  type SignupMode,
  type SignupPatch,
  type SignupPolicy,
} from '@/shell/setup/panel-api';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Note } from '../plugins/marketplace-ui';
import { Panel } from '../system/shared';
import { isStale, isVerificationUnavailable } from './api';
import { refreshSignIn, signupPolicyQuery } from './queries';

const MODES: readonly SegmentedOption<SignupMode>[] = [
  { value: 'invite', label: 'Invite only' },
  { value: 'domain', label: 'Company domain' },
  { value: 'approval', label: 'Approval' },
  { value: 'closed', label: 'Closed' },
];

const HINT: Record<SignupMode, string> = {
  invite: 'Only people with an invite can join. Invites always work, in every mode.',
  domain:
    'Anyone with a verified address in an allowed domain may sign up and gets the role below.',
  approval:
    'Anyone with a verified address can ask for access. An administrator decides in the queue below.',
  closed: 'Nobody can sign up. Invites still work.',
};

const ROLES: readonly { value: 'member' | 'guest'; label: string }[] = [
  { value: 'member', label: 'Member' },
  { value: 'guest', label: 'Guest' },
];

/** A host name with at least one dot, lowercase (the server compares exactly, no subdomains). */
const DOMAIN = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/;

const TAG =
  'inline-flex h-5 items-center gap-1 rounded-[5px] bg-sunken pl-2 pr-1 font-mono text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

type Refusal = 'verification' | 'stale';

/**
 * The sign-up card of Admin > Sign-in (mockup `policyCard`): who may create an account (invite
 * only, company domain, approval, closed), the allowed domains and the role. Changes are drafted
 * and saved together with `If-Match` (the revision read). Company domain without a domain cannot
 * be saved. `409 verification_unavailable` says the mode needs a way to confirm addresses and
 * leaves the mode as it was; a stale revision (`412 version_conflict`) reads the policy again.
 * The role of Approval is only the default of the requests queue: the server keeps no such
 * setting, so it is held in the page. `409 account_required` (a mode other than closed while this
 * Wrapt has no account, OV1b plan D8) opens the create-account dialog and saves again afterwards.
 */
export function SignupPolicyCard({
  stepUp,
  approvalRole,
  onApprovalRole,
}: {
  stepUp: StepUp;
  approvalRole: 'member' | 'guest';
  onApprovalRole: (role: 'member' | 'guest') => void;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const accountRequired = useAccountRequired();
  const query = useQuery(signupPolicyQuery(api));
  const [mode, setMode] = useState<SignupMode | undefined>(undefined);
  const [domains, setDomains] = useState<string[] | undefined>(undefined);
  const [role, setRole] = useState<'member' | 'guest' | undefined>(undefined);
  const [typed, setTyped] = useState('');
  const [typedBad, setTypedBad] = useState(false);
  const [refusal, setRefusal] = useState<Refusal | undefined>(undefined);
  const [failure, setFailure] = useState<string | undefined>(undefined);
  const save = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((change: { policy: SignupPolicy; patch: SignupPatch }) =>
      patchSignup(api, change.policy, change.patch, newIdempotencyKey()),
    ),
  });

  const policy = query.data;
  const reset = () => {
    setMode(undefined);
    setDomains(undefined);
    setRole(undefined);
    setTyped('');
    setTypedBad(false);
  };

  if (query.isPending) {
    return (
      <Panel title="Sign-up">
        <div className="p-4">
          <LoadingState label="Loading the sign-up policy" />
        </div>
      </Panel>
    );
  }
  if (policy === undefined) {
    return (
      <Panel title="Sign-up">
        <div className="p-4">
          <ErrorState
            title="Couldn't load the sign-up policy"
            onRetry={() => {
              void query.refetch();
            }}
          />
        </div>
      </Panel>
    );
  }

  const shown: SignupMode = mode ?? policy.mode;
  const shownDomains = domains ?? policy.domains;
  const shownRole = role ?? policy.domain_role;
  const changed =
    shown !== policy.mode ||
    (shown === 'domain' &&
      (shownDomains.join(',') !== policy.domains.join(',') || shownRole !== policy.domain_role));
  const blocked = shown === 'domain' && shownDomains.length === 0;

  const addDomain = () => {
    const value = typed.trim().toLowerCase();
    if (!DOMAIN.test(value) || value.length > 253) {
      setTypedBad(true);
      return;
    }
    setTypedBad(false);
    setTyped('');
    if (!shownDomains.includes(value)) setDomains([...shownDomains, value]);
  };

  const submit = () => {
    setRefusal(undefined);
    setFailure(undefined);
    const patch: SignupPatch =
      shown === 'domain'
        ? { mode: shown, domains: shownDomains, domain_role: shownRole }
        : { mode: shown };
    save.mutate(
      { policy, patch },
      {
        onSuccess: (saved) => {
          stepUp.dismiss();
          queryClient.setQueryData<SignupPolicy>(signupPolicyQuery(api).queryKey, saved);
          refreshSignIn(api);
          reset();
        },
        onError: (error) => {
          if (accountRequired.handle(error, submit)) return;
          if (stepUp.handle(error)) return;
          if (isVerificationUnavailable(error)) {
            reset();
            setRefusal('verification');
          } else if (isStale(error)) {
            reset();
            setRefusal('stale');
            refreshSignIn(api);
          } else {
            setFailure(writeErrorMessage(error, 'save the sign-up policy'));
          }
        },
      },
    );
  };

  return (
    <Panel
      title="Sign-up"
      tools={<span className="text-sm text-fg-2">Who may create an account</span>}
    >
      <div className="flex flex-col gap-3.5 p-4">
        {refusal === 'verification' && (
          <Note tone="warn" alert>
            <span>
              <b>This mode needs a verified email address.</b> Addresses cannot be confirmed yet.
              Set up mail in Admin, System, with password sign-in on, or turn on a provider that is
              trusted for email. The mode is unchanged.
            </span>
          </Note>
        )}
        {refusal === 'stale' && (
          <Note tone="warn" alert>
            Sign-up changed elsewhere. The latest is shown: make your change again.
          </Note>
        )}
        {failure !== undefined && (
          <p role="alert" className="text-md text-bad-ink">
            {failure}
          </p>
        )}
        <div className="flex flex-col gap-[5px]">
          <span className="text-sm font-medium text-fg-2">Mode</span>
          <SegmentedControl
            label="Mode"
            options={MODES}
            value={shown}
            onValueChange={(next) => {
              setRefusal(undefined);
              setMode(next);
            }}
            className="self-start"
          />
          <span className="text-[12px] text-fg-2">{HINT[shown]}</span>
        </div>
        {shown === 'domain' && (
          <div className="flex flex-col gap-1.5">
            <label htmlFor="signup-domain" className="text-sm font-medium text-fg-2">
              Allowed email domains
            </label>
            <div className="flex flex-wrap items-center gap-1.5">
              {shownDomains.length === 0 ? (
                <span className="text-sm text-fg-2">No domain yet: nobody can sign up.</span>
              ) : (
                shownDomains.map((domain) => (
                  <span key={domain} className={TAG}>
                    {domain}
                    <button
                      type="button"
                      aria-label={`Remove ${domain}`}
                      className="grid size-4 cursor-pointer place-items-center rounded-[4px] hover:bg-hover"
                      onClick={() => {
                        setDomains(shownDomains.filter((d) => d !== domain));
                      }}
                    >
                      <Icon icon={X} size={12} />
                    </button>
                  </span>
                ))
              )}
            </div>
            <div className="flex gap-2">
              <Input
                id="signup-domain"
                className="max-w-[260px] font-mono"
                placeholder="partner.example"
                autoComplete="off"
                spellCheck={false}
                aria-invalid={typedBad || undefined}
                value={typed}
                onChange={(event) => {
                  setTyped(event.target.value);
                  setTypedBad(false);
                }}
                onKeyDown={(event) => {
                  if (event.key !== 'Enter') return;
                  event.preventDefault();
                  addDomain();
                }}
              />
              <Button size="sm" onClick={addDomain}>
                Add domain
              </Button>
            </div>
            {typedBad && (
              <span className="text-sm text-bad-ink">Enter a domain such as partner.example.</span>
            )}
          </div>
        )}
        {(shown === 'domain' || shown === 'approval') && (
          <div className="flex flex-col gap-1.5">
            <span className="text-sm font-medium text-fg-2">
              {shown === 'domain' ? 'Role for new accounts' : 'Default role when approving'}
            </span>
            <Select
              items={ROLES}
              value={shown === 'domain' ? shownRole : approvalRole}
              onValueChange={(next) => {
                if (next === null) return;
                if (shown === 'domain') setRole(next);
                else onApprovalRole(next);
              }}
            >
              <SelectTrigger
                aria-label={
                  shown === 'domain' ? 'Role for new accounts' : 'Default role when approving'
                }
                className="w-32"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {ROLES.map((item) => (
                  <SelectItem key={item.value} value={item.value}>
                    {item.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        )}
        <div>
          <Button
            variant="primary"
            disabled={!changed || blocked || save.isPending || write.disabled}
            onClick={submit}
          >
            Save sign-up
          </Button>
        </div>
      </div>
      {accountRequired.dialog}
    </Panel>
  );
}
