import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type { CreateInviteResponse, Role } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Switch,
  Textarea,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Info } from 'lucide-react';
import { useId, useState, type ReactNode } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { isAccountRequired } from '@/shell/account/api';
import { useAccountRequired } from '@/shell/account/use-account-required';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { FIRST_INVITE_KEY, firstInviteQuery } from '@/shell/first-invite/queries';
import { inviteMemberNote } from '@/shell/onboarding/copy';
import { onboardingQuery } from '@/shell/onboarding/queries';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { invitesQuery, usersQuery } from '../queries';
import { createInvites } from './api';
import { FirstInviteChecklist } from './FirstInviteChecklist';
import { InviteResult } from './InviteResult';
import { MAX_INVITE_EMAILS, parseEmails } from './rows';

const ROLES: readonly { value: Role; label: string }[] = [
  { value: 'member', label: 'Member' },
  { value: 'guest', label: 'Guest' },
  { value: 'admin', label: 'Admin' },
];

/** `409 first_invite_checklist_incomplete`: the first invite waits for the checklist (ADR-0125 section 7). */
function isChecklistIncomplete(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.kind === 'conflict' &&
    error.code === 'first_invite_checklist_incomplete'
  );
}

function Note({ tone, children }: { tone?: 'warn'; children: ReactNode }) {
  return (
    <div
      className={
        tone === 'warn'
          ? 'flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-[9px] text-[12.5px]'
          : 'flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-[9px] text-[12.5px]'
      }
    >
      <Icon
        icon={Info}
        size={14}
        className={tone === 'warn' ? 'mt-px flex-none text-warn-ink' : 'mt-px flex-none text-fg-3'}
      />
      <span>{children}</span>
    </div>
  );
}

/** The member note: the instance's required steps name what a member must connect. */
function MemberNote() {
  const { api } = useShellServices();
  const onboarding = useQuery(onboardingQuery(api));
  return <Note>{inviteMemberNote(onboarding.data?.steps ?? [])}</Note>;
}

function RoleNote({ role }: { role: Role }) {
  if (role === 'admin')
    return (
      <Note tone="warn">
        Inviting an admin needs step-up: you will be asked to confirm your sign-in first.
      </Note>
    );
  if (role === 'guest')
    return (
      <Note>Guests can sign in with any Google account and are not asked to connect anything.</Note>
    );
  return <MemberNote />;
}

/**
 * Invite people (mockup `MODALS.invite`, plan T5): addresses, role, the email switch, then a
 * result per address with its link. An admin invite answered `step_up_required` shows the shared
 * prompt and is sent again by the same button after the sign-in. The links live in this
 * component's state only: the mutation is dropped as soon as it settles, no query cache entry.
 */
export function InviteDialog({
  open,
  onOpenChange,
  emailEnabled,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** `email_enabled` of the invites list, absent while it loads; `false` shows the not-configured note. */
  emailEnabled?: boolean | undefined;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const stepUp = useStepUp();
  const accountRequired = useAccountRequired();
  const router = useRouter();
  const ids = useId();
  // The checklist is read each time the dialog opens; while it loads, or if the read fails, the
  // form shows and the server's 409 brings the checklist back (the gate is the server's).
  const checklist = useQuery({ ...firstInviteQuery(api), enabled: open });
  const [proceed, setProceed] = useState(false);
  const refreshChecklist = () => {
    void queryClient.invalidateQueries({ queryKey: FIRST_INVITE_KEY });
  };
  const [text, setText] = useState('');
  const [role, setRole] = useState<Role>('member');
  const [sendEmail, setSendEmail] = useState(true);
  const [error, setError] = useState('');
  const [result, setResult] = useState<{
    response: CreateInviteResponse;
    emailRequested: boolean;
  } | null>(null);

  const mailConfigured = emailEnabled !== false;
  const create = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn(
      (v: { body: Parameters<typeof createInvites>[1]; idempotencyKey: string }) =>
        createInvites(api, v.body, { idempotencyKey: v.idempotencyKey }),
    ),
  });

  const close = () => {
    setText('');
    setRole('member');
    setSendEmail(true);
    setError('');
    setResult(null);
    setProceed(false);
    create.reset();
    stepUp.dismiss();
    onOpenChange(false);
  };

  /** One send; a fresh key each time, so a repeat after `account_required` is a new request. */
  const send = (emails: string[]) => {
    const emailRequested = mailConfigured && sendEmail;
    create.mutate(
      {
        body: { emails, role, send_email: emailRequested },
        idempotencyKey: newIdempotencyKey(),
      },
      {
        onSuccess: (response) => {
          stepUp.dismiss();
          setResult({ response, emailRequested });
          // The lists behind the dialog show the new rows; the links stay in `result`.
          void queryClient.invalidateQueries({ queryKey: invitesQuery(api).queryKey });
          void queryClient.invalidateQueries({ queryKey: usersQuery(api).queryKey });
          // The first invite is made: the checklist never comes back.
          refreshChecklist();
          create.reset();
        },
        onError: (failure) => {
          if (isChecklistIncomplete(failure)) {
            setProceed(false);
            void queryClient.invalidateQueries({ queryKey: FIRST_INVITE_KEY });
            return;
          }
          const again = () => {
            send(emails);
          };
          if (accountRequired.handle(failure, again)) return;
          stepUp.handle(failure);
        },
      },
    );
  };

  const submit = () => {
    const emails = parseEmails(text);
    if (emails.length === 0) {
      setError('Enter at least one email address.');
      return;
    }
    if (emails.length > MAX_INVITE_EMAILS) {
      setError(
        `${String(emails.length)} addresses is too many: invite up to ${String(MAX_INVITE_EMAILS)} at a time.`,
      );
      return;
    }
    setError('');
    send(emails);
  };

  const pending = checklist.data?.phase === 'pending' ? checklist.data : null;
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent>
        {!result && !proceed && pending ? (
          <FirstInviteChecklist
            checklist={pending}
            onContinue={() => {
              setProceed(true);
            }}
            onCancel={close}
            onGo={(section) => {
              close();
              void router.navigate({ to: '/admin/$section', params: { section } });
            }}
            onMove={() => {
              close();
              void router.navigate({ to: '/settings/$section', params: { section: 'move' } });
            }}
            onCreateAccount={() => {
              accountRequired.open(refreshChecklist);
            }}
          />
        ) : result ? (
          <InviteResult
            response={result.response}
            emailRequested={result.emailRequested}
            onDone={close}
          />
        ) : (
          <form
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              submit();
            }}
          >
            <DialogHeader>
              <DialogTitle>Invite people</DialogTitle>
              <DialogDescription>
                Each person gets a single-use link that expires in 24 hours.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <div className="flex flex-col gap-1">
                <label htmlFor={`${ids}-emails`} className="text-sm font-medium text-fg-2">
                  Email addresses
                </label>
                <Textarea
                  id={`${ids}-emails`}
                  rows={4}
                  value={text}
                  placeholder="maya.ortiz@wrapt.example, daniel.park@wrapt.example"
                  aria-invalid={error ? true : undefined}
                  aria-describedby={`${ids}-emails-hint`}
                  onChange={(event) => {
                    setText(event.target.value);
                  }}
                />
                <p id={`${ids}-emails-hint`} className="text-[12px] text-fg-3">
                  Separate with commas, spaces or new lines. Up to {MAX_INVITE_EMAILS} at a time.
                </p>
              </div>

              <div className="flex flex-col gap-1">
                <span id={`${ids}-role`} className="text-sm font-medium text-fg-2">
                  Role
                </span>
                <Select
                  items={ROLES}
                  value={role}
                  onValueChange={(next) => {
                    if (next !== null) setRole(next);
                  }}
                >
                  <SelectTrigger aria-labelledby={`${ids}-role`}>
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
              <RoleNote role={role} />

              {mailConfigured ? (
                <div className="flex items-start gap-2">
                  <Switch
                    id={`${ids}-mail`}
                    checked={sendEmail}
                    onCheckedChange={setSendEmail}
                    aria-label="Send the invite by email"
                    className="mt-0.5"
                  />
                  <label htmlFor={`${ids}-mail`} className="flex flex-col gap-0.5 text-md">
                    <span>Send the invite by email</span>
                    <span className="text-[12px] text-fg-3">
                      Off: you get the links and send them yourself.
                    </span>
                  </label>
                </div>
              ) : (
                <Note tone="warn">
                  Email is not configured, so Wrapt cannot send invites. You get a link for each
                  person: copy it and send it yourself.
                </Note>
              )}

              {stepUp.prompt}
              {error && (
                <p role="alert" className="text-[12.5px] text-bad-ink">
                  {error}
                </p>
              )}
              {create.isError &&
                !isStepUpRequired(create.error) &&
                !isAccountRequired(create.error) &&
                !isChecklistIncomplete(create.error) && (
                  <p role="alert" className="text-[12.5px] text-bad-ink">
                    {writeErrorMessage(create.error, 'send the invites')}
                  </p>
                )}
            </DialogBody>
            <DialogFooter>
              <Button type="button" onClick={close}>
                Cancel
              </Button>
              <WriteGate>
                {(disabled) => (
                  <Button type="submit" variant="primary" disabled={disabled || create.isPending}>
                    Send invites
                  </Button>
                )}
              </WriteGate>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
      {accountRequired.dialog}
    </Dialog>
  );
}
