import { useEffect, useRef, type ReactNode } from 'react';
import './setup.css';

/** One screen of the path, under the buttons. */
export interface Dot {
  id: string;
  label: string;
  /** The person was there: the dot opens it again. */
  visited: boolean;
}

export interface ShellProps {
  /** The screen that is open; a new one gets the focus, or its only field does. */
  screen: string;
  /** How far the person is, 0 to 1: the height of the glow. */
  progress: number;
  children: ReactNode;
}

/** The page of setup: one column in the middle over the glow (mockup `.ob.ob3`). */
export function Shell({ screen, progress, children }: ShellProps) {
  const main = useRef<HTMLElement>(null);
  const first = useRef(screen);
  useEffect(() => {
    // The first screen leaves the focus where the browser puts it.
    if (first.current === screen) return;
    first.current = '';
    const field = main.current?.querySelector<HTMLElement>('[data-first-field]');
    (field ?? main.current)?.focus({ preventScroll: true });
    window.scrollTo({ top: 0 });
  }, [screen]);
  return (
    <div
      className="ob3 ob3-root"
      style={{ '--p': Math.min(1, Math.max(0, progress)).toFixed(3) } as React.CSSProperties}
    >
      <main ref={main} className="ob3-page" tabIndex={-1} data-screen={screen}>
        {children}
      </main>
    </div>
  );
}

export interface NavProps {
  onBack?: (() => void) | undefined;
  /** The main button. Without `onNext` it submits the form it stands in. */
  next?: string;
  onNext?: () => void;
  disabled?: boolean;
  /** Why the button waits. */
  wait?: string | null;
  skip?: { label?: string; onSkip: () => void } | null;
  dots?:
    | {
        items: readonly Dot[];
        current: string;
        onGo: (id: string) => void;
        /** Also for two screens: a module's setup may be that short. */
        always?: boolean;
      }
    | undefined;
}

/** Back and the main button, "Skip for now" where skipping is allowed, then the dots. */
export function Nav({
  onBack,
  next = 'Continue',
  onNext,
  disabled = false,
  wait = null,
  skip = null,
  dots,
}: NavProps) {
  return (
    <>
      {wait === null ? null : (
        <p id="setup-wait" className="ob3-note">
          {wait}
        </p>
      )}
      <div className="ob3-nav">
        {onBack === undefined ? null : (
          <button type="button" className="ob3-back" onClick={onBack}>
            Back
          </button>
        )}
        <button
          type={onNext === undefined ? 'submit' : 'button'}
          className="ob3-cta"
          disabled={disabled || wait !== null}
          {...(wait === null ? {} : { 'aria-describedby': 'setup-wait' })}
          {...(onNext === undefined ? {} : { onClick: onNext })}
        >
          {next}
        </button>
      </div>
      {skip === null ? null : (
        <button type="button" className="ob3-skip" onClick={skip.onSkip}>
          {skip.label ?? 'Skip for now'}
        </button>
      )}
      {dots === undefined || (dots.items.length < 3 && dots.always !== true) ? null : (
        <nav className="ob3-dots" aria-label="Progress">
          {dots.items.map((dot) => {
            const current = dot.id === dots.current;
            return (
              <button
                key={dot.id}
                type="button"
                className={current ? 'cur' : dot.visited ? 'v' : ''}
                aria-label={dot.label}
                title={dot.label}
                {...(current ? { 'aria-current': 'step' as const } : {})}
                disabled={!current && !dot.visited}
                onClick={() => {
                  if (!current) dots.onGo(dot.id);
                }}
              />
            );
          })}
        </nav>
      )}
    </>
  );
}
