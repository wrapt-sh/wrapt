import { Button, Input } from '@wrapt/ui';
import { useState } from 'react';
import { AuthField } from './AuthCard';
import { strengthOf, type StrengthLevel } from './strength';

/** The `.ob-str` bar colours by level (`data-s`). */
const BAR: Record<StrengthLevel, string> = {
  empty: 'bg-accent',
  short: 'bg-bad',
  fine: 'bg-warn',
  strong: 'bg-good',
};
const TEXT: Record<StrengthLevel, string> = {
  empty: 'text-fg-2',
  short: 'text-bad-ink',
  fine: 'text-fg-2',
  strong: 'text-good-ink',
};

export interface PasswordFieldProps {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  /** The server's answer to this password (`invalid_password`), shown under the hint. */
  error?: string;
  autoComplete?: string;
  disabled?: boolean;
}

/**
 * A new-password field (mockup `obPwField`): the input with a show or hide toggle and the
 * length-only strength hint under it (plan D7), then the server's error if there is one.
 */
export function PasswordField({
  id,
  label,
  value,
  onChange,
  error,
  autoComplete = 'new-password',
  disabled = false,
}: PasswordFieldProps) {
  const [shown, setShown] = useState(false);
  const strength = strengthOf(value);
  const hintId = `${id}-hint`;
  const errorId = `${id}-error`;
  return (
    <AuthField id={id} label={label}>
      <div className="relative">
        <Input
          id={id}
          type={shown ? 'text' : 'password'}
          autoComplete={autoComplete}
          value={value}
          disabled={disabled}
          aria-describedby={error === undefined ? hintId : `${hintId} ${errorId}`}
          {...(error === undefined ? {} : { 'aria-invalid': true })}
          onChange={(event) => {
            onChange(event.target.value);
          }}
          className="pr-[58px]"
        />
        <Button
          type="button"
          variant="ghost"
          size="sm"
          aria-label={shown ? 'Hide password' : 'Show password'}
          aria-pressed={shown}
          className="absolute top-1/2 right-[3px] h-[26px] -translate-y-1/2"
          onClick={() => {
            setShown((s) => !s);
          }}
        >
          {shown ? 'Hide' : 'Show'}
        </Button>
      </div>
      <div
        id={hintId}
        data-s={strength.level}
        aria-live="polite"
        className="mt-0.5 flex flex-col gap-[5px]"
      >
        <div className="h-1 overflow-hidden rounded-full bg-line">
          <i
            className={`block h-full rounded-[inherit] transition-[width,background] duration-150 ${BAR[strength.level]}`}
            style={{ width: `${String(strength.width)}%` }}
          />
        </div>
        <span className={`text-sm ${TEXT[strength.level]}`}>{strength.text}</span>
      </div>
      {error === undefined ? null : (
        <span id={errorId} role="alert" className="text-sm text-bad-ink">
          {error}
        </span>
      )}
    </AuthField>
  );
}
