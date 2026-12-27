import type { ReactNode } from 'react';
import { Glyph } from '../setup/look/art';
import { CopyButton, Head } from '../setup/look/parts';

/** The parts of a module's setup beyond the main setup's (mockup `plugin-setup.js`). */

/** The question, with one sentence below it. The page's title is the view bar's. */
export const SetupHead = ({ title, children }: { title: string; children?: ReactNode }) => (
  <Head title={title} level={2} dense>
    {children}
  </Head>
);

/** The tile a question's fields stand in. A second one goes below the first with `gap`. */
export const SetupPanel = ({ gap = false, children }: { gap?: boolean; children: ReactNode }) => (
  <div className={gap ? 'ob3-panel center ps-gap' : 'ob3-panel center'}>{children}</div>
);

/** One line with something to do on its right. */
export const SetupRow = ({ children }: { children: ReactNode }) => (
  <div className="ps-line">{children}</div>
);

/** Something Wrapt waits for, or that has arrived. */
export function SetupState({
  done,
  title,
  children,
}: {
  done: boolean;
  title: string;
  children?: ReactNode;
}) {
  return (
    <div className={done ? 'ps-wait ok' : 'ps-wait'} role="status">
      <span className={done ? 'ob3-m ok' : 'ob3-m run'} aria-hidden="true">
        {done ? '✓' : null}
      </span>
      <span>
        <b>{title}</b>
        {children === undefined ? null : <span className="d">{children}</span>}
      </span>
    </div>
  );
}

/** A text to copy that needs its line breaks. */
export const SetupCode = ({ text, label }: { text: string; label: string }) => (
  <div className="ps-code">
    <pre aria-label={label}>
      <code>{text}</code>
    </pre>
    <CopyButton text={text} name={`Copy: ${label}`} />
  </div>
);

/** One of several things to tick. */
export function SetupCheck({
  checked,
  title,
  children,
  onChange,
}: {
  checked: boolean;
  title: string;
  children?: ReactNode;
  onChange: (checked: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      className="ob3-opt ps-row"
      onClick={() => {
        onChange(!checked);
      }}
    >
      <span className="ob3-mark sq" aria-hidden="true">
        {checked ? <Glyph name="check" /> : null}
      </span>
      <span>
        <span className="ob3-ot">{title}</span>
        {children === undefined ? null : <span className="ob3-od">{children}</span>}
      </span>
    </button>
  );
}

export const SetupChecks = ({ label, children }: { label: string; children: ReactNode }) => (
  <div className="ps-rows" role="group" aria-label={label}>
    {children}
  </div>
);

/** A short list to choose one from, under its label. */
export function SetupSelect({
  id,
  label,
  hint,
  value,
  options,
  onChange,
}: {
  id: string;
  label: string;
  hint?: string;
  value: string;
  options: readonly { value: string; label: string }[];
  onChange: (value: string) => void;
}) {
  return (
    <div className="ob3-field">
      <label htmlFor={id}>{label}</label>
      <select
        id={id}
        className="input"
        value={value}
        {...(hint === undefined ? {} : { 'aria-describedby': `${id}-hint` })}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      >
        {options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
      {hint === undefined ? null : (
        <span id={`${id}-hint`} className="ob3-hint">
          {hint}
        </span>
      )}
    </div>
  );
}

/** What to do first, below the last heading. */
export const SetupActions = ({ children }: { children: ReactNode }) => (
  <div className="ps-next">{children}</div>
);
