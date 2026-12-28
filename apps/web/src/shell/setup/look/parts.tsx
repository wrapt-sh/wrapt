import { AgentMark, Logo, type Agent } from '@wrapt/ui';
import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from 'react';
import { strengthOf } from '../plan/strength';
import { Glyph, type GlyphName } from './art';

/** The parts of the setup screens (mockup `o3Head` to `o3Fact`). `setup.css` draws them. */

const join = (...names: (string | false | undefined)[]) => names.filter(Boolean).join(' ');

export interface HeadProps {
  title: string;
  children?: ReactNode;
  /** Start shows the logo; a finished or a failed setup a small state mark. */
  mark?: 'logo' | 'check' | 'warn';
  /** Less space below, for a full screen. */
  dense?: boolean;
  /** 2 where the page has its own title already: a module's setup inside the app. */
  level?: 1 | 2;
}

export function Head({ title, children, mark, dense = false, level = 1 }: HeadProps) {
  const Title = level === 1 ? 'h1' : 'h2';
  return (
    <header className={join('ob3-head', dense && 'dense')}>
      {mark === undefined ? null : mark === 'logo' ? (
        <span className="ob3-logo">
          <Logo size={76} />
        </span>
      ) : (
        <span className={join('ob3-state', mark)}>
          <Glyph name={mark} />
        </span>
      )}
      <Title>{title}</Title>
      {children === undefined ? null : <p className="ob3-sub">{children}</p>}
    </header>
  );
}

/** The small (i) with the longer explanation. Escape and leaving it close it. */
export function Info({ label = 'More', children }: { label?: string; children: ReactNode }) {
  const details = useRef<HTMLDetailsElement>(null);
  const close = () => {
    if (details.current !== null) details.current.open = false;
  };
  return (
    <details
      ref={details}
      className="ob3-info"
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) close();
      }}
    >
      <summary
        aria-label={label}
        title={label}
        onKeyDown={(event) => {
          if (event.key !== 'Escape' || details.current?.open !== true) return;
          event.stopPropagation();
          close();
        }}
      >
        i
      </summary>
      <div className="ob3-pop" role="note">
        {children}
      </div>
    </details>
  );
}

export interface LineProps {
  tone?: 'faint' | 'bad';
  info?: ReactNode;
  /** Keeps its place but shows nothing. */
  hidden?: boolean;
  children: ReactNode;
}

/** One sentence under the panel, with the rest behind an (i). */
export function Line({ tone, info, hidden = false, children }: LineProps) {
  return (
    <div
      className={join('ob3-line', tone, hidden && 'gone')}
      {...(tone === 'bad' ? { role: 'alert' } : {})}
    >
      <span>{children}</span>
      {info === undefined ? null : <Info>{info}</Info>}
    </div>
  );
}

export function Pill({
  tone,
  children,
}: {
  tone?: 'good' | 'warn' | 'bad' | 'rec';
  children: ReactNode;
}) {
  return <span className={join('ob3-pill', tone)}>{children}</span>;
}

/** The quiet pill button; `strong` is the filled one. */
export function Soft({
  strong = false,
  className,
  ...props
}: ComponentProps<'button'> & { strong?: boolean }) {
  return (
    <button type="button" {...props} className={join('ob3-soft', strong && 'strong', className)} />
  );
}

/** A page of a vendor, in a new tab. */
export function OutLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a className="ob3-soft" href={href} target="_blank" rel="noopener noreferrer">
      {children} <span aria-hidden="true">↗</span>
    </a>
  );
}

export const IconBox = ({ name }: { name: GlyphName }) => (
  <span className="ob3-ic">
    <Glyph name={name} />
  </span>
);

/** An agent's own logo; its name stands beside it. */
export const AgentIcon = ({ agent, label }: { agent: Agent; label: string }) => (
  <span className="ob3-ic" aria-hidden="true">
    <AgentMark agent={agent} label={label} />
  </span>
);

/** A small heading inside a panel. */
export const Label = ({ children }: { children: ReactNode }) => (
  <div className="ob3-lab">{children}</div>
);

export interface FieldProps extends Omit<ComponentProps<'input'>, 'onChange' | 'id'> {
  id: string;
  label: string;
  value: string;
  onValue: (value: string) => void;
  hint?: ReactNode;
  error?: string | null | undefined;
  mono?: boolean;
}

const describedBy = (id: string, hint: boolean, error: boolean): { 'aria-describedby'?: string } =>
  hint || error
    ? {
        'aria-describedby': [hint && `${id}-hint`, error && `${id}-error`]
          .filter(Boolean)
          .join(' '),
      }
    : {};

/** The sentence under a field that was refused. */
export const Problem = ({ id, children }: { id?: string; children: ReactNode }) => (
  <p className="ob3-bad" role="alert" {...(id === undefined ? {} : { id })}>
    {children}
  </p>
);

/** A label, an input, its hint and what is wrong with it. */
export function Field({
  id,
  label,
  onValue,
  hint,
  error,
  mono = false,
  className,
  ...input
}: FieldProps) {
  const bad = error !== undefined && error !== null;
  return (
    <div className={join('ob3-field', className)}>
      <label htmlFor={id}>{label}</label>
      <input
        autoComplete="off"
        spellCheck={false}
        {...input}
        id={id}
        className={join('input', mono && 'mono')}
        {...describedBy(id, hint !== undefined, bad)}
        {...(bad ? { 'aria-invalid': true } : {})}
        onChange={(event) => {
          onValue(event.target.value);
        }}
      />
      {hint === undefined ? null : (
        <span id={`${id}-hint`} className="ob3-hint">
          {hint}
        </span>
      )}
      {bad ? <Problem id={`${id}-error`}>{error}</Problem> : null}
    </div>
  );
}

/** A new password, with Show and the hint about its length. */
export function PasswordInput({
  id,
  label,
  value,
  onValue,
  error,
}: Pick<FieldProps, 'id' | 'label' | 'value' | 'onValue' | 'error'>) {
  const [shown, setShown] = useState(false);
  const strength = strengthOf(value);
  const bad = error !== undefined && error !== null;
  return (
    <div className="ob3-field">
      <label htmlFor={id}>{label}</label>
      <div className="ob3-pw">
        <input
          id={id}
          className="input"
          type={shown ? 'text' : 'password'}
          autoComplete="new-password"
          spellCheck={false}
          value={value}
          {...describedBy(id, true, bad)}
          {...(bad ? { 'aria-invalid': true } : {})}
          onChange={(event) => {
            onValue(event.target.value);
          }}
        />
        <button
          type="button"
          aria-label={shown ? 'Hide password' : 'Show password'}
          aria-pressed={shown}
          onClick={() => {
            setShown((now) => !now);
          }}
        >
          {shown ? 'Hide' : 'Show'}
        </button>
      </div>
      <div className="ob3-bar" data-s={strength.level} aria-hidden="true">
        <i style={{ width: `${String(strength.width)}%` }} />
      </div>
      <span id={`${id}-hint`} className="ob3-hint" aria-live="polite">
        {strength.text}
      </span>
      {bad ? <Problem id={`${id}-error`}>{error}</Problem> : null}
    </div>
  );
}

/** How long "Copied" stands. */
const COPIED_MS = 2000;

/** Copies a text and says so. Where the browser refuses, it says that. */
export function CopyButton({
  text,
  label = 'Copy',
  name,
}: {
  text: string;
  label?: string;
  /** What is copied, for a screen reader, when several stand together. */
  name?: string;
}) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle');
  useEffect(() => {
    if (state === 'idle') return undefined;
    const timer = setTimeout(() => {
      setState('idle');
    }, COPIED_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [state]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setState('copied');
    } catch {
      setState('failed');
    }
  };
  return (
    <Soft
      {...(name === undefined || state !== 'idle' ? {} : { 'aria-label': name })}
      onClick={() => {
        void copy();
      }}
    >
      <span aria-live="polite">
        {state === 'copied' ? 'Copied' : state === 'failed' ? 'Select and copy it' : label}
      </span>
    </Soft>
  );
}

/** A command to copy, or something else on one line that `name` says. */
export const Command = ({ text, name = 'Copy the command' }: { text: string; name?: string }) => (
  <div className="ob3-copy">
    <code>{text}</code>
    <CopyButton text={text} name={name} />
  </div>
);

/** One fact on Done. */
export const Fact = ({
  icon,
  label,
  children,
}: {
  icon: GlyphName;
  label: string;
  children: ReactNode;
}) => (
  <div className="ob3-fact">
    <IconBox name={icon} />
    <span>
      <span className="k">{label}</span>
      <b>{children}</b>
    </span>
  </div>
);
