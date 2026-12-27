import { Button, Icon, Input, cn } from '@wrapt/ui';
import { Check, Copy } from 'lucide-react';
import { useId, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { Fine } from './ui';

/** Puts `text` on the clipboard; false when the browser refuses or has no clipboard. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** The mockup's `.ob-chip`: a small state label, with a dot for the good, warn and bad tones. */
export function Chip({
  tone,
  children,
}: {
  tone?: 'good' | 'warn' | 'bad' | 'rec' | undefined;
  children: ReactNode;
}) {
  const dot = tone === 'good' || tone === 'warn' || tone === 'bad';
  return (
    <span
      className={cn(
        'inline-flex h-5 flex-none items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs font-medium whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]',
        tone === 'rec' && 'text-accent-ink',
      )}
    >
      {dot ? (
        <span
          aria-hidden="true"
          className={cn(
            'size-1.5 rounded-full',
            tone === 'good' && 'bg-good',
            tone === 'warn' && 'bg-warn',
            tone === 'bad' && 'bg-bad',
          )}
        />
      ) : null}
      {children}
    </span>
  );
}

/** A labelled form field with a muted hint under it (the mockup's `.field`). */
export function Field({
  label,
  hint,
  htmlFor,
  children,
}: {
  label: string;
  hint?: ReactNode;
  htmlFor?: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      {htmlFor === undefined ? (
        <span className="text-md font-medium">{label}</span>
      ) : (
        <label htmlFor={htmlFor} className="text-md font-medium">
          {label}
        </label>
      )}
      {children}
      {hint === undefined ? null : <Fine>{hint}</Fine>}
    </div>
  );
}

/** A monospace text input with a label (a name, a domain, a code). */
export function TextField({
  label,
  value,
  onChange,
  placeholder,
  hint,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  hint?: ReactNode;
}) {
  const id = useId();
  return (
    <Field label={label} htmlFor={id} hint={hint}>
      <Input
        id={id}
        className="font-mono"
        value={value}
        placeholder={placeholder}
        autoComplete="off"
        spellCheck={false}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
    </Field>
  );
}

export const SELECT_CLASS =
  'h-control w-full min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

/** A command or a line to copy: the text in a code block, a Copy button under it. */
export function CodeBlock({
  label,
  text,
  extra,
}: {
  label: string;
  text: string;
  extra?: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">{label}</span>
      <section aria-label={label}>
        <pre className="m-0 overflow-x-auto rounded-[7px] bg-sunken px-3 py-2.5 font-mono text-[12.5px] whitespace-pre-wrap [overflow-wrap:anywhere]">
          {text}
        </pre>
      </section>
      <div className="flex flex-wrap items-center gap-2">
        {extra}
        <span className="flex-1" />
        <Button
          size="sm"
          aria-label={`Copy the ${label.toLowerCase()}`}
          onClick={() => {
            void copyText(text).then((copied) => {
              notify({ title: copied ? 'Copied' : "Couldn't copy" });
            });
          }}
        >
          <Icon icon={Copy} size={13} />
          Copy
        </Button>
      </div>
    </div>
  );
}

export type StepState = 'done' | 'now' | 'todo' | 'bad';

export interface StepItem {
  id: string;
  state: StepState;
  title: ReactNode;
  text?: ReactNode;
  extra?: ReactNode;
}

const NUM =
  'inline-grid size-[22px] flex-none place-items-center rounded-full border text-[11.5px]';

/** The mockup's `mvStepsHtml`: numbered steps, a tick when done, a bang when failed. */
export function Steps({ steps }: { steps: StepItem[] }) {
  return (
    <ol className="m-0 flex list-none flex-col gap-2.5 p-0">
      {steps.map((step, i) => (
        <li
          key={step.id}
          data-status={step.state}
          {...(step.state === 'now' ? { 'aria-current': 'step' as const } : {})}
          className="flex gap-3 rounded-lg border border-line p-3.5"
        >
          {step.state === 'done' ? (
            <span aria-hidden="true" className={`${NUM} border-good bg-good text-on-glyph`}>
              <Icon icon={Check} size={12} />
            </span>
          ) : step.state === 'bad' ? (
            <span aria-hidden="true" className={`${NUM} border-bad bg-bad text-on-glyph`}>
              !
            </span>
          ) : (
            <span aria-hidden="true" className={`${NUM} border-line-2 text-fg-2`}>
              {i + 1}
            </span>
          )}
          <div className="flex min-w-0 flex-1 flex-col gap-2">
            <h4 className="m-0 text-[13.5px] font-medium">
              {step.title}
              <span className="sr-only">
                {step.state === 'done'
                  ? ', done'
                  : step.state === 'bad'
                    ? ', failed'
                    : step.state === 'now'
                      ? ', now'
                      : ', waiting'}
              </span>
            </h4>
            {step.text === undefined ? null : (
              <div className="text-[13px] text-fg-2">{step.text}</div>
            )}
            {step.extra}
          </div>
        </li>
      ))}
    </ol>
  );
}

/** The mockup's `.ob-bar.ob-wait`: a bar that moves while something is awaited. */
export function WaitBar() {
  return (
    <div role="progressbar" aria-label="Working" className="h-1.5 w-full rounded-full bg-sunken">
      <i className="block h-full w-2/5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
    </div>
  );
}

export const Mono = ({ children }: { children: ReactNode }) => (
  <code className="font-mono text-[12.5px] [overflow-wrap:anywhere]">{children}</code>
);
