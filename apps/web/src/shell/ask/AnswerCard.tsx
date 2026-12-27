import { formatRef, parseRef } from '@wrapt/api-client/refs';
import { Button, Icon, Pill, Spinner, cn } from '@wrapt/ui';
import { Check, Clock, Copy, Info, Lock, MessageSquare, X } from 'lucide-react';
import type { ReactNode } from 'react';
import { notify } from '@/data/notify';
import { MarkdownText } from '@/shell/comments/MarkdownText';
import { useHomeBox } from '@/shell/home/box-context';
import { fillPillTitles, MAX_PILLS, pillOf } from '@/shell/home/pills';
import type { LaunchPill } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { ErrorState } from '@/shell/states/States';
import { lastTurn, MAX_TURNS, type Ask, type AskStep, type AskTurn } from './api';
import { CitationChip } from './CitationChip';
import { useAskSession } from './session';
import type { AskRefusal, AskSession } from './use-ask';

/** "claude-opus-5-5" → "Claude Opus 5.5"; any other id as it is. */
export function modelName(id: string | null): string | null {
  if (id === null) return null;
  const m = /^claude-([a-z]+)-(\d+)-(\d+)/.exec(id);
  if (!m?.[1]) return id;
  return `Claude ${m[1].charAt(0).toUpperCase()}${m[1].slice(1)} ${String(m[2])}.${String(m[3])}`;
}

/** "13:42" in the person's time zone (the device's when the name is not one Intl knows). */
function clockIn(at: string | number, zone: string | null | undefined): string {
  const date = new Date(at);
  const format = (timeZone: string | undefined) =>
    new Intl.DateTimeFormat('en-GB', {
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
      timeZone,
    }).format(date);
  try {
    return format(zone ?? undefined);
  } catch {
    return format(undefined);
  }
}

/** The answer's text without the ref brackets: `[[T-205]]` → `T-205`, `[[T-205|label]]` → `label`. */
export function plainAnswer(markdown: string): string {
  return markdown.replace(/\[\[([^\]|]+)(?:\|([^\]]+))?\]\]/g, (_, ref: string, label?: string) =>
    (label ?? ref).trim(),
  );
}

const canonical = (ref: string): string => {
  const parsed = parseRef(ref);
  return parsed.ok ? formatRef(parsed.value) : ref;
};

/** What *Continue in a thread* carries: the turn's context, then its citations; at most 10. */
function continueRefs(turn: AskTurn): string[] {
  const out: string[] = [];
  for (const ref of [...turn.context, ...turn.citations]) {
    const key = canonical(ref);
    if (!out.includes(key)) out.push(key);
  }
  return out.slice(0, MAX_PILLS);
}

/** The filled stop square of the mockup (and of the threads composer's Stop). */
function StopIcon({ size }: { size: number }) {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      aria-hidden="true"
      fill="currentColor"
      className="flex-none"
    >
      <rect x="5.5" y="5.5" width="13" height="13" rx="3" stroke="none" />
    </svg>
  );
}

function Question({ text }: { text: string }) {
  return (
    <p className="lp-q flex items-start gap-2 font-medium text-fg">
      <Icon icon={MessageSquare} size={14} className="mt-[3px] flex-none text-fg-3" />
      <span className="min-w-0 break-words">{text}</span>
    </p>
  );
}

function Note({
  icon,
  tone,
  children,
  action,
}: {
  icon: typeof Info | 'stop';
  tone?: 'bad';
  children: ReactNode;
  action?: ReactNode;
}) {
  return (
    <div
      className={cn(
        'lp-note flex flex-wrap items-center gap-2.5 rounded-lg bg-sunken px-3 py-2.5 text-[13px] text-fg-2 shadow-[inset_0_0_0_1px_var(--color-line)]',
        tone === 'bad' && 'bad',
      )}
    >
      {icon === 'stop' ? (
        <StopIcon size={14} />
      ) : (
        <Icon icon={icon} size={14} className={cn('flex-none', tone === 'bad' && 'text-bad-ink')} />
      )}
      <span className="min-w-[180px] flex-1">{children}</span>
      {action}
    </div>
  );
}

function Steps({ steps }: { steps: readonly AskStep[] }) {
  const working = steps.some((s) => s.state === 'running');
  return (
    <ol aria-label="Steps" className="lp-steps flex flex-col gap-1.5 text-[13px] text-fg-2">
      {steps.map((step, i) => (
        <li
          // A step has no id; its place in the turn is stable.
          key={i}
          className={cn(
            'lp-step flex items-center gap-2',
            step.state === 'running' && 'cur text-fg',
          )}
        >
          {step.state === 'running' ? (
            <Spinner size="sm" label="Working" className="mx-px" />
          ) : step.state === 'failed' ? (
            <Icon icon={X} size={14} className="flex-none text-bad-ink" />
          ) : (
            <Icon icon={Check} size={14} className="flex-none text-good" />
          )}
          <span className="min-w-0 truncate">{step.label}</span>
        </li>
      ))}
      {working ? null : (
        <li className="lp-step cur flex items-center gap-2 text-fg">
          <Spinner size="sm" label="Working" className="mx-px" />
          <span>Thinking</span>
        </li>
      )}
    </ol>
  );
}

/** An inline citation: the mockup's `chip(ref, true)`. */
const inlineChip = (ref: string) => <CitationChip refId={ref} short />;

function Answer({ turn }: { turn: AskTurn }) {
  return (
    <div
      data-ask-answer
      className="lp-a text-md leading-[1.55] text-fg [&_ol]:my-0 [&_ol]:mb-2 [&_ol]:pl-5 [&_p]:my-0 [&_p]:mb-2 [&>div>:last-child]:mb-0"
    >
      <MarkdownText markdown={turn.answer_md ?? ''} refs={turn.citations} chip={inlineChip} />
    </div>
  );
}

function Sources({ refs }: { refs: readonly string[] }) {
  if (refs.length === 0) return null;
  return (
    <div data-ask-sources className="lp-src flex flex-wrap items-center gap-1.5">
      <span className="eyebrow mr-1 text-[11px] font-medium tracking-[0.06em] text-fg-3 uppercase">
        Sources
      </span>
      {refs.map((ref) => (
        <CitationChip key={ref} refId={ref} />
      ))}
    </div>
  );
}

/** SHL-FR-31's AI label: the model, the prompt version and the time (plan E7; ADR-0129 m1). */
function AiLabel({ turn }: { turn: AskTurn }) {
  const { bootstrap } = useShellServices();
  const zone = bootstrap.preferences.time_zone ?? bootstrap.user.timezone;
  const parts = [
    modelName(turn.model),
    turn.prompt_version === null ? null : `shell.ask v${String(turn.prompt_version)}`,
    clockIn(turn.finished_at ?? turn.started_at, zone),
  ].filter((p): p is string => p !== null);
  return (
    <span className="lp-ai inline-flex items-center gap-2 text-[12px]">
      <Pill variant="accent">AI</Pill>
      <span className="text-fg-3" title="Model, prompt version and time">
        {parts.join(' · ')}
      </span>
    </span>
  );
}

/** A turn above the last one: its question and its answer (or why it has none). */
function EarlierTurn({ turn, withheld }: { turn: AskTurn; withheld: boolean }) {
  return (
    <div className="lp-turn flex flex-col gap-2 border-b border-line pb-3">
      <Question text={turn.question} />
      {turn.answer_md !== null ? (
        <Answer turn={turn} />
      ) : turn.error && !withheld ? (
        <p className="text-[13px] text-fg-3">{turn.error.message}</p>
      ) : null}
    </div>
  );
}

function refusalNote(refusal: AskRefusal, zone: string | null | undefined, reset: () => void) {
  if (refusal.kind === 'rate')
    return (
      <Note icon={Clock}>
        You have asked 20 questions in the last hour. You can ask again at{' '}
        {clockIn(refusal.until, zone)}.
      </Note>
    );
  if (refusal.kind === 'closed')
    return (
      <Note
        icon={Info}
        action={
          <Button size="sm" onClick={reset}>
            Start a new question
          </Button>
        }
      >
        This question takes no more follow-ups.
      </Note>
    );
  return <Note icon={Info}>{refusal.message}</Note>;
}

interface Actions {
  session: AskSession;
  /** *Continue in a thread* is offered: the thread mode is available here. */
  canContinue: boolean;
  onContinue: (turn: AskTurn) => void;
  onNew: () => void;
}

/** The last turn by its state (ADR-0129 "How a run ends"; mockup `lpCard`). */
function LastTurn({ ask, turn, actions }: { ask: Ask; turn: AskTurn; actions: Actions }) {
  const { session, canContinue, onContinue, onNew } = actions;
  const cont = canContinue ? (
    <Button
      size="sm"
      onClick={() => {
        onContinue(turn);
      }}
    >
      Continue in a thread
    </Button>
  ) : null;
  const again = (label: string) => (
    <Button size="sm" disabled={session.sending} onClick={session.retry}>
      {label}
    </Button>
  );
  // A withheld ask (ADR-0129 "Every read re-checks access"; HL2 as built) serves only the
  // questions: whatever the turn's state, the card says the access changed.
  if (ask.error?.code === 'ask_access_changed' && turn.state !== 'running')
    return (
      <>
        <Question text={turn.question} />
        <Note icon={Lock} action={again('Ask again')}>
          Your access changed since this answer; ask again.
        </Note>
      </>
    );
  if (turn.state === 'running')
    return (
      <>
        <Question text={turn.question} />
        <Steps steps={turn.steps} />
      </>
    );
  if (turn.state === 'answered') {
    const closed = ask.turns.length >= MAX_TURNS;
    return (
      <>
        <Question text={turn.question} />
        <Answer turn={turn} />
        <Sources refs={turn.citations} />
        <div className="lp-foot flex flex-wrap items-center gap-1.5 border-t border-line pt-2.5">
          <AiLabel turn={turn} />
          <span className="spacer flex-1" />
          {closed ? null : (
            <>
              {cont}
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  // The clipboard is absent outside a secure context: that is a failed copy too.
                  void Promise.resolve()
                    .then(() => navigator.clipboard.writeText(plainAnswer(turn.answer_md ?? '')))
                    .then(
                      () => true,
                      () => false,
                    )
                    .then((copied) => {
                      notify({ title: copied ? 'Copied the answer' : "Couldn't copy the answer" });
                    });
                }}
              >
                <Icon icon={Copy} size={14} />
                Copy
              </Button>
            </>
          )}
        </div>
        {closed ? (
          <Note
            icon={Info}
            action={
              <Button size="sm" onClick={onNew}>
                Start a new question
              </Button>
            }
          >
            This question has had five follow-ups.
          </Note>
        ) : null}
      </>
    );
  }
  if (turn.state === 'canceled')
    return (
      <>
        <Question text={turn.question} />
        <Note icon="stop" action={again('Ask again')}>
          Stopped.
        </Note>
      </>
    );
  // Failed: by the reason (ADR-0129 "How a run ends"), or the ask's own error when it is withheld.
  const code = turn.error?.code ?? ask.error?.code;
  return (
    <>
      <Question text={turn.question} />
      {code === 'ask_limit' ? (
        <Note icon={Info} action={cont}>
          This question needed more steps than Ask allows. Try a narrower question, or continue in a
          thread.
        </Note>
      ) : code === 'ask_access_changed' ? (
        <Note icon={Lock} action={again('Ask again')}>
          Your access changed since this answer; ask again.
        </Note>
      ) : code === 'interrupted' ? (
        <Note icon={Info} tone="bad" action={again('Try again')}>
          The answer was interrupted.
        </Note>
      ) : (
        <Note icon={Info} tone="bad" action={again('Try again')}>
          Ask could not answer this.
        </Note>
      )}
    </>
  );
}

/**
 * The answer card (mockup `lpCard`, `.lp-ans`; plan E7, HL6; ADR-0129 decision 7): the question
 * and its follow-ups; while a turn runs its steps and *Stop*; when answered the answer (Markdown,
 * with a chip only for a cited ref), the Sources, the AI label, *Continue in a thread* (only where
 * the thread mode is available), *Copy* and *New question*; and the states for a failure, the
 * limit, the hour's limit, an access change, a stop and the fifth follow-up. Not shown before the
 * first question.
 */
export function AnswerCard({ canContinue }: { canContinue: boolean }) {
  const session = useAskSession();
  const box = useHomeBox();
  const { bootstrap, registry, refs: resolver } = useShellServices();
  if (!session) return null;
  const { ask, refusal } = session;
  if (ask === undefined && refusal === null && !session.readFailed) return null;
  const zone = bootstrap.preferences.time_zone ?? bootstrap.user.timezone;
  const turn = lastTurn(ask);
  const running = turn?.state === 'running';
  const closed = turn?.state === 'answered' && (ask?.turns.length ?? 0) >= MAX_TURNS;

  const onNew = (): void => {
    session.reset();
    box.setText('');
    box.setPills(() => []);
    box.focus();
  };
  const onContinue = (from: AskTurn): void => {
    const refs = continueRefs(from);
    const pills: LaunchPill[] = refs.map((ref) => pillOf(registry, ref, null));
    session.reset();
    box.fill({ mode: 'thread', text: from.question, pills });
    // Titles arrive as the refs resolve for the person; nothing is sent (plan E7).
    fillPillTitles(resolver, refs, box.setPills);
  };

  const right = running ? (
    <Button size="sm" disabled={session.stopping} onClick={session.stop}>
      <StopIcon size={14} />
      Stop
    </Button>
  ) : closed ? null : (
    <Button size="sm" variant="ghost" onClick={onNew}>
      New question
    </Button>
  );

  return (
    <section
      aria-label="Answer"
      aria-live="polite"
      className="panel lp-ans min-w-0 rounded-md border border-line bg-surface shadow-sm"
    >
      <div className="panel-h flex items-center gap-2 px-3.5 pt-3 pb-1.5">
        <span className="eyebrow text-[11px] font-medium tracking-[0.06em] text-fg-3 uppercase">
          Ask
        </span>
        <span className="flex-1" />
        {right}
      </div>
      <div className="panel-b flex flex-col gap-3 px-3.5 pb-3.5">
        {session.readFailed ? (
          <ErrorState title="Couldn't load the answer" onRetry={session.refresh} />
        ) : null}
        {ask
          ? ask.turns
              .slice(0, -1)
              .map((earlier) => (
                <EarlierTurn key={earlier.seq} turn={earlier} withheld={ask.error !== null} />
              ))
          : null}
        {ask && turn ? (
          <LastTurn ask={ask} turn={turn} actions={{ session, canContinue, onContinue, onNew }} />
        ) : null}
        {refusal ? (
          <>
            {turn?.question === refusal.question ? null : <Question text={refusal.question} />}
            {refusalNote(refusal, zone, onNew)}
          </>
        ) : null}
      </div>
    </section>
  );
}
