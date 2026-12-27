import { ApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  Kbd,
  Pill,
  SegmentedControl,
  Textarea,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Building2, Info } from 'lucide-react';
import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { useMailServices } from './services';
import {
  isMailNotEnabled,
  isSendUncertain409,
  newMessageKey,
  problemReason,
  sendMutationOptions,
  type SendAttempt,
} from './api';
import { emailHint, failedText, MAIL_COPY, UNKNOWN_OUTCOME } from './copy';
import { clearDraft, currentReturnPath, peekDraft, saveDraft } from './draftStore';
import { MailMarkdown } from './MailMarkdown';
import { ReconnectEmailButton } from './ReconnectEmailButton';
import { RecipientField } from './RecipientField';
import type { MailSourceRef, Recipient, SendMessageBody, SendRequest } from './types';
import { useEmailState } from './useEmailState';
import { canSend, composeError, MAX_SUBJECT, parseCc } from './validate';

export interface ComposeEmailDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The recipients the dialog opens with. */
  to?: readonly Recipient[];
  /** Where the email starts from, shown top right ("From Kestrel Robotics, CRM company"). */
  srcLabel: string;
  /** The context tag before the subject (a company, an outlet). */
  ctx?: string;
  subject?: string;
  body?: string;
  /** What the send is recorded against (`source_ref`); omitted when the person writes it by hand. */
  sourceRef?: MailSourceRef;
  /** CRM keys the send is made from, for example `['P-12', 'C-4']`. */
  subjectRefs?: readonly string[];
  /** Called with the server's answer once the email was accepted. */
  onSent?: (request: SendRequest) => void;
  /** Adds "View on timeline" to the toast after a send. */
  onViewTimeline?: () => void;
  /**
   * The same-origin path the Google sign-in returns to, and the key the draft is kept under.
   * Default: the current path with its search. Put the screen's selection (a partner) in it.
   */
  returnTo?: string;
}

/**
 * The compose dialog (mockup `MODALS.mail`, `mockup/mail.js`; PRD-13, ADR-0110 section 3): sends
 * Markdown through the person's own Gmail. Mount-on-open: closing drops the state, so each open
 * has one idempotency key, minted once and shared by a double click.
 */
export function ComposeEmailDialog(props: ComposeEmailDialogProps) {
  return props.open ? <ComposeForm {...props} /> : null;
}

function Field({ label, id, children }: { label: ReactNode; id: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1.25">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children}
    </div>
  );
}

function ComposeForm({
  onOpenChange,
  to = [],
  srcLabel,
  ctx,
  subject: initialSubject = '',
  body: initialBody = '',
  sourceRef,
  subjectRefs = [],
  onSent,
  onViewTimeline,
  returnTo,
}: ComposeEmailDialogProps) {
  const { api } = useMailServices();
  const email = useEmailState();
  const ids = useId();
  const [returnPath] = useState(() => returnTo ?? currentReturnPath());
  // A draft kept before the Google redirect wins over the prefill; the effect below takes it out
  // of storage (reading it must not, a render may run twice).
  const [restored] = useState(() => peekDraft(returnPath));
  useEffect(() => {
    clearDraft(returnPath);
  }, [returnPath]);

  const [recipients, setRecipients] = useState<Recipient[]>(() => [...(restored?.to ?? to)]);
  const [toQuery, setToQuery] = useState('');
  const [cc, setCc] = useState(restored?.cc ?? '');
  const [subject, setSubject] = useState(restored?.subject ?? initialSubject);
  const [body, setBody] = useState(restored?.body ?? initialBody);
  const [preview, setPreview] = useState(false);
  const [problem, setProblem] = useState('');
  const [sendError, setSendError] = useState('');
  const [serverNotEnabled, setServerNotEnabled] = useState(false);
  const [discarding, setDiscarding] = useState(false);
  const [done, setDone] = useState(false);
  const [key, setKey] = useState(newMessageKey);
  const inFlight = useRef(false);
  const keepButton = useRef<HTMLButtonElement>(null);

  const draft = { to: recipients.map((r) => r.email), cc, subject, body };
  const enabled = email.state === 'enabled' && !serverNotEnabled;
  const hintState = serverNotEnabled && email.state === 'enabled' ? 'off' : email.state;
  const error = problem || sendError || composeError(draft);
  const dirty = [body, subject, cc, toQuery].some((v) => v.trim() !== '');
  // The address is the connection's `display_name`; `external_account_id` is Google's account id.
  const fromAddress = email.connection?.display_name ?? undefined;

  const send = useMutation<SendRequest, Error, SendAttempt>(sendMutationOptions(api));

  const submit = (): void => {
    if (!enabled || email.isLoading || !canSend(draft) || inFlight.current || done || discarding)
      return;
    inFlight.current = true;
    setSendError('');
    const message: SendMessageBody = {
      to: draft.to,
      cc: parseCc(cc),
      subject: subject.trim(),
      body_md: body,
      subject_refs: [...subjectRefs],
      ...(sourceRef === undefined ? {} : { source_ref: sourceRef }),
    };
    const attempt: SendAttempt = { key, body: message };
    send.mutate(attempt, {
      onSuccess: (request) => {
        if (request.status === 'failed') {
          setSendError(failedText(request.error_code));
          // Gmail's answer was lost: the same key keeps a second click from sending twice. A
          // definite failure left nothing behind, so the next try is a new send.
          if (request.error_code !== UNKNOWN_OUTCOME) setKey(newMessageKey());
          return;
        }
        setDone(true);
        clearDraft(returnPath);
        notify({
          title: MAIL_COPY.sentToast,
          ...(onViewTimeline === undefined
            ? {}
            : { action: { label: MAIL_COPY.viewOnTimeline, onClick: onViewTimeline } }),
        });
        // The sender's Sent panels show the new send at once; the CRM refreshes its own timeline.
        void invalidateQueries({
          predicate: (query) => query.queryKey.includes('mail_sent'),
        }).catch(() => undefined);
        onSent?.(request);
        onOpenChange(false);
      },
      onError: (e) => {
        if (isMailNotEnabled(e)) {
          setServerNotEnabled(true);
          setSendError(MAIL_COPY.notEnabled);
        } else {
          // A reused key means this one is spent on a different message: the next click is new.
          if (problemReason(e) === 'idempotency_key_reused') setKey(newMessageKey());
          // A lost answer (network, 5xx, 409 in_flight or a replay of a completed key) may have sent it: say so, and keep the key
          // so a deliberate retry is deduplicated by the server. Never retried automatically.
          const uncertain =
            !(e instanceof ApiError) || e.status === 0 || e.status >= 500 || isSendUncertain409(e);
          // The reused-key refusal is a 422 too, but it stored nothing: not a validation message to show.
          const keyReused = problemReason(e) === 'idempotency_key_reused';
          setSendError(
            uncertain
              ? MAIL_COPY.maySent
              : !keyReused && e instanceof ApiError && e.status === 422
                ? e.message
                : MAIL_COPY.notSentRetry,
          );
        }
      },
      onSettled: () => {
        inFlight.current = false;
      },
    });
  };

  /** Cancel, Esc, the backdrop and the close button: a draft with text asks first. */
  const requestClose = (): void => {
    if (discarding) {
      setDiscarding(false);
      return;
    }
    // A send in flight keeps the dialog: closing would unmount it before the outcome (toast,
    // `onSent`, or the error) is handled.
    if (send.isPending) return;
    if (dirty) setDiscarding(true);
    else onOpenChange(false);
  };

  useEffect(() => {
    if (discarding) keepButton.current?.focus();
  }, [discarding]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
      event.preventDefault();
      submit();
    }
  };

  const keepText = (): void => {
    saveDraft(returnPath, { to: recipients, cc, subject, body });
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) requestClose();
      }}
    >
      <DialogContent className="@min-[600px]:w-[min(640px,calc(100%-32px))]">
        {/* The Cmd+Enter handler is delegated; the controls inside are the interactive elements. */}
        {/* eslint-disable-next-line jsx-a11y/no-static-element-interactions */}
        <div onKeyDown={onKeyDown} className="flex flex-col">
          <DialogHeader className="flex-row items-center justify-between gap-3 pb-1">
            <DialogTitle className="text-[16px]">{MAIL_COPY.title}</DialogTitle>
            <DialogDescription className="inline-flex items-center gap-1.5 text-sm text-fg-3">
              <Icon icon={Building2} size={14} />
              <span>{srcLabel}</span>
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-4">
            <div className="flex flex-col gap-1.25">
              <span id={`${ids}-from`} className="text-sm font-medium text-fg-2">
                From
              </span>
              <div
                role="group"
                aria-labelledby={`${ids}-from`}
                className="flex min-h-7.5 items-center gap-2.5 rounded-sm border border-line bg-sunken px-2.25 text-sm"
              >
                <span className="font-mono">{fromAddress ?? 'Your Gmail address'}</span>
                {email.isLoading ? null : (
                  <Pill variant={enabled ? 'run' : 'idle'} className="ml-auto">
                    {emailHint(hintState)}
                  </Pill>
                )}
              </div>
            </div>
            <Field label="To" id={`${ids}-to`}>
              <RecipientField
                id={`${ids}-to`}
                recipients={recipients}
                onChange={setRecipients}
                query={toQuery}
                onQueryChange={setToQuery}
                onProblem={setProblem}
              />
            </Field>
            <Field
              label={
                <>
                  Cc <span className="font-normal text-fg-3">(optional)</span>
                </>
              }
              id={`${ids}-cc`}
            >
              <Input
                id={`${ids}-cc`}
                value={cc}
                placeholder="Addresses, separated by commas"
                onChange={(event) => {
                  setCc(event.target.value);
                  setProblem('');
                }}
              />
            </Field>
            <Field label="Subject" id={`${ids}-subject`}>
              <div className="flex items-center gap-1.5">
                {ctx ? (
                  <span
                    data-slot="mail-context"
                    className="inline-flex h-5 items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]"
                  >
                    <Icon icon={Building2} size={12} />
                    {ctx}
                  </span>
                ) : null}
                <Input
                  id={`${ids}-subject`}
                  className="flex-1"
                  value={subject}
                  maxLength={MAX_SUBJECT}
                  placeholder="Subject"
                  onChange={(event) => {
                    setSubject(event.target.value);
                  }}
                />
              </div>
            </Field>
            <div className="flex flex-col gap-1.25">
              <div className="flex items-center justify-between">
                <label htmlFor={`${ids}-body`} className="text-sm font-medium text-fg-2">
                  Message
                </label>
                <SegmentedControl
                  label="Write or preview"
                  value={preview ? 'preview' : 'write'}
                  onValueChange={(v) => {
                    setPreview(v === 'preview');
                  }}
                  options={[
                    { value: 'write', label: 'Write' },
                    { value: 'preview', label: 'Preview' },
                  ]}
                />
              </div>
              {preview ? (
                <MailMarkdown text={body} />
              ) : (
                <Textarea
                  id={`${ids}-body`}
                  rows={9}
                  className="min-h-47.5 text-md"
                  value={body}
                  placeholder="Write in Markdown"
                  onChange={(event) => {
                    setBody(event.target.value);
                  }}
                />
              )}
            </div>
            <p role="alert" className="min-h-4 text-[12.5px] text-bad-ink">
              {error}
            </p>
          </div>
          {discarding ? (
            <div className="flex items-center gap-2 border-t border-line px-5 pt-3 pb-4">
              <span
                role="alertdialog"
                aria-label={MAIL_COPY.discard.title}
                className="inline-flex max-w-67.5 items-center gap-1.5 text-xs"
              >
                <b className="font-medium">{MAIL_COPY.discard.title}</b>{' '}
                <span className="text-fg-3">{MAIL_COPY.discard.detail}</span>
              </span>
              <span className="flex-1" />
              <Button
                ref={keepButton}
                type="button"
                onClick={() => {
                  setDiscarding(false);
                }}
              >
                {MAIL_COPY.discard.keep}
              </Button>
              <Button
                type="button"
                variant="primary"
                className="border-bad bg-bad hover:border-bad hover:bg-bad"
                onClick={() => {
                  clearDraft(returnPath);
                  onOpenChange(false);
                }}
              >
                {MAIL_COPY.discard.confirm}
              </Button>
            </div>
          ) : (
            <div className="flex items-center gap-2 border-t border-line px-5 pt-3 pb-4">
              <span className="inline-flex max-w-67.5 items-center gap-1.5 text-xs text-fg-3">
                {enabled || email.isLoading ? (
                  MAIL_COPY.enabledNote
                ) : (
                  <>
                    <Icon icon={Info} size={14} className="shrink-0" />
                    {MAIL_COPY.keptNote}
                  </>
                )}
              </span>
              <span className="flex-1" />
              <Button type="button" onClick={requestClose}>
                {MAIL_COPY.cancel}
              </Button>
              {enabled || email.isLoading ? (
                <Button
                  type="button"
                  variant="primary"
                  aria-keyshortcuts="Control+Enter Meta+Enter"
                  disabled={!enabled || !canSend(draft) || send.isPending || done}
                  onClick={submit}
                >
                  {MAIL_COPY.send}
                  <Kbd
                    aria-hidden="true"
                    className="ml-1.5 border-0 bg-white/20 font-mono text-on-primary"
                  >
                    ⌘↵
                  </Kbd>
                </Button>
              ) : (
                <ReconnectEmailButton returnTo={returnPath} onBeforeRedirect={keepText} />
              )}
            </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
