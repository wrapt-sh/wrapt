import { Button, Icon, Logo } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { ComponentProps, ReactNode } from 'react';

/**
 * The card of the pages before sign-in and of the first-run checklist (mockup `obCard` and its
 * `.ob-*` rules): the brand, then the content, centred on the page background.
 */

export interface AuthPageProps {
  children: ReactNode;
}

/** `.ob`: the page. A `main` landmark so the card has a place in the document. */
export function AuthPage({ children }: AuthPageProps) {
  return (
    <main className="flex min-h-screen flex-col items-center bg-bg px-4 pb-14">{children}</main>
  );
}

export interface AuthCardProps {
  children: ReactNode;
  /** `.ob-card.wide` (the checklist). */
  wide?: boolean;
  /** The instance name beside the logo (`GET /auth/options`); defaults to the product name. */
  instanceName?: string;
}

/** `.ob-card`. */
export function AuthCard({ children, wide = false, instanceName = 'Wrapt' }: AuthCardProps) {
  return (
    <div
      data-slot="auth-card"
      className={
        wide
          ? 'mt-12 flex w-[min(560px,100%)] flex-col gap-[18px] rounded-lg border border-line bg-surface p-7 shadow-sm'
          : 'mt-[72px] flex w-[min(420px,100%)] flex-col gap-[18px] rounded-lg border border-line bg-surface p-7 shadow-sm'
      }
    >
      <AuthBrand name={instanceName} />
      {children}
    </div>
  );
}

/** `obBrand()`: the logo and the name, the first row of a card of the pages before sign-in. */
export function AuthBrand({ name = 'Wrapt' }: { name?: string }) {
  return (
    <div className="flex items-center gap-2 text-[15px]">
      <Logo size={26} />
      <b className="font-semibold">{name}</b>
    </div>
  );
}

export interface AuthTextProps {
  title: string;
  children?: ReactNode;
}

/** `.ob-text`: the heading and the muted sentence under it. */
export function AuthText({ title, children }: AuthTextProps) {
  return (
    <div className="flex flex-col gap-1.5">
      <h1 className="text-[20px] leading-tight font-semibold tracking-[-0.012em] text-fg">
        {title}
      </h1>
      {children === undefined ? null : <p className="m-0 text-fg-2">{children}</p>}
    </div>
  );
}

/** `.ob-btns`. */
export function AuthButtons({ children }: { children: ReactNode }) {
  return <div className="flex flex-col gap-2.5">{children}</div>;
}

/** `.ob-fine`. */
export function AuthFine({ children }: { children: ReactNode }) {
  return <p className="m-0 text-center text-sm text-fg-2">{children}</p>;
}

/** `.ob-ask`: the note that names who to ask. */
export function AuthAsk({ children }: { children: ReactNode }) {
  return (
    <p className="m-0 flex items-center gap-2 rounded-md bg-sunken px-3 py-2.5 text-fg-2">
      <Icon icon={Info} size={14} className="text-fg-2" />
      {children}
    </p>
  );
}

/** `.ob-wide`: a full-width primary button (34px high, 13px text). */
export function AuthButton({ className, ...props }: ComponentProps<typeof Button>) {
  return (
    <Button
      variant="primary"
      className={['h-[34px] w-full justify-center text-base', className].filter(Boolean).join(' ')}
      {...props}
    />
  );
}

/** `.ob-wide` with the `.ob-g` letter: the Google button. */
export function GoogleButton({ children, ...props }: ComponentProps<typeof Button>) {
  return (
    <AuthButton {...props}>
      <span
        aria-hidden="true"
        className="mr-2 inline-grid size-[18px] place-items-center rounded-full bg-surface text-[11px] font-bold text-fg"
      >
        G
      </span>
      {children}
    </AuthButton>
  );
}

/** `.ob-or`: a hairline with "or" in the middle between two ways to sign in. */
export function AuthDivider({ children = 'or' }: { children?: ReactNode }) {
  return (
    <div className="flex items-center gap-2.5 text-sm text-fg-2 before:h-px before:flex-1 before:bg-line before:content-[''] after:h-px after:flex-1 after:bg-line after:content-['']">
      <span>{children}</span>
    </div>
  );
}

/** `.conn-note.bad`: an inline failure under the form, announced to screen readers. */
export function AuthError({ children, id }: { children: ReactNode; id?: string }) {
  return (
    <div
      {...(id === undefined ? {} : { id })}
      role="alert"
      className="flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))] px-3 py-[9px] text-[12.5px]"
    >
      <Icon icon={Info} size={14} className="mt-px flex-none text-bad-ink" />
      <span>{children}</span>
    </div>
  );
}

/** `.conn-note` and `.conn-note.warn`: a quiet note, or a warning (throttled). */
export function AuthNote({
  children,
  tone = 'info',
  role,
}: {
  children: ReactNode;
  tone?: 'info' | 'warn';
  role?: 'alert' | 'status';
}) {
  return (
    <div
      {...(role === undefined ? {} : { role })}
      className={
        tone === 'warn'
          ? 'flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-[9px] text-[12.5px]'
          : 'flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-[9px] text-[12.5px]'
      }
    >
      <Icon
        icon={Info}
        size={14}
        className={tone === 'warn' ? 'mt-px flex-none text-warn-ink' : 'mt-px flex-none text-fg-2'}
      />
      <span>{children}</span>
    </div>
  );
}

/** `.field`: a label over one control. */
export function AuthField({
  id,
  label,
  children,
  aside,
}: {
  id: string;
  label: string;
  children: ReactNode;
  /** `.ob-lrow`: something on the label's row, on the right (Forgot password). */
  aside?: ReactNode;
}) {
  const labelNode = (
    <label htmlFor={id} className="text-sm font-medium text-fg-2">
      {label}
    </label>
  );
  return (
    <div className="flex flex-col gap-[5px]">
      {aside === undefined ? (
        labelNode
      ) : (
        <div className="flex items-baseline justify-between gap-2 text-sm">
          {labelNode}
          {aside}
        </div>
      )}
      {children}
    </div>
  );
}

/** `.ob-link`: an accent link inside the fine print. */
export function AuthLink({ className, children, ...props }: ComponentProps<'a'>) {
  return (
    <a
      className={['font-medium text-accent hover:underline', className].filter(Boolean).join(' ')}
      {...props}
    >
      {children}
    </a>
  );
}

/** `.connect`: a command to run, with its own Copy button. */
export function AuthCode({ children }: { children: string }) {
  return (
    <div className="flex items-center gap-2 rounded-md bg-sunken px-2.5 py-2">
      <code className="min-w-0 flex-1 font-mono text-[12px] [overflow-wrap:anywhere]">
        {children}
      </code>
      <Button
        size="sm"
        onClick={() => {
          try {
            void navigator.clipboard.writeText(children).catch(() => undefined);
          } catch {
            // No clipboard here (an insecure origin): the command stays selectable.
          }
        }}
      >
        Copy
      </Button>
    </div>
  );
}
