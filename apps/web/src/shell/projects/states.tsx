import { Button } from '@wrapt/ui';
import { Box, Lock } from 'lucide-react';
import type { ReactNode } from 'react';

/** The centred message of the project states; markup and copy follow `mockup` `.prj-state`. */
function StateView({
  icon,
  heading,
  lines,
  children,
}: {
  icon: ReactNode;
  heading: string;
  lines: readonly string[];
  children?: ReactNode;
}) {
  return (
    <section className="mx-auto my-[90px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
      <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
        {icon}
      </span>
      <h2 className="mt-1.5 text-lg font-semibold">{heading}</h2>
      {lines.map((line) => (
        <p key={line} className="text-md text-fg-2">
          {line}
        </p>
      ))}
      {children ? <div className="mt-2.5 flex gap-2">{children}</div> : null}
    </section>
  );
}

export interface NoAccessProps {
  projectName: string;
  /** The person's first project, when there is one. */
  goTo?: { name: string; onGo: () => void };
}

/**
 * "You don't have access to this project" (PRD-14 5.6). The members endpoint refuses a
 * non-member, so no admin names are shown: the generic ask, and no item name from the project.
 */
export function NoAccess({ projectName, goTo }: NoAccessProps) {
  return (
    <StateView
      icon={<Lock />}
      heading="You don’t have access to this project"
      lines={[
        `You are not a member of ${projectName}. Ask a workspace admin to add you.`,
        'Nothing from the project is shown here, and no item names.',
      ]}
    >
      {goTo ? <Button onClick={goTo.onGo}>Go to {goTo.name}</Button> : null}
    </StateView>
  );
}

export interface ModuleOffProps {
  moduleLabel: string;
  projectName: string;
  /** A project admin (or a workspace admin) may turn the module on. */
  canTurnOn: boolean;
  onTurnOn?: () => void;
  pending?: boolean;
  icon?: ReactNode;
  /** "Go to Home". */
  onGoHome?: () => void;
}

/** "<Module> is off in <Project>" (PRD-14 5.6). */
export function ModuleOff({
  moduleLabel,
  projectName,
  canTurnOn,
  onTurnOn,
  pending = false,
  icon,
  onGoHome,
}: ModuleOffProps) {
  return (
    <StateView
      icon={icon ?? <Box />}
      heading={`${moduleLabel} is off in ${projectName}`}
      lines={[
        'The module’s data is kept. Switching it back on restores everything, including keys and links.',
      ]}
    >
      {canTurnOn ? (
        <Button variant="primary" disabled={pending} onClick={onTurnOn}>
          Turn on {moduleLabel}
        </Button>
      ) : (
        <span className="text-fg-3">Ask a project admin to turn it on.</span>
      )}
      {onGoHome ? <Button onClick={onGoHome}>Go to Home</Button> : null}
    </StateView>
  );
}

export interface ArchivedBannerProps {
  projectName: string;
  /** Threads keeps running sessions; the other modules are read-only. */
  variant?: 'readonly' | 'threads';
}

/** The archived banner (`mockup` `.prj-banner`). */
export function ArchivedBanner({ projectName, variant = 'readonly' }: ArchivedBannerProps) {
  const text =
    variant === 'threads'
      ? `${projectName} is archived. Threads already started keep working; new threads cannot be started here.`
      : `${projectName} is archived and read-only. Its data is kept; a workspace admin can restore it under Admin → Projects.`;
  return (
    <div
      role="status"
      className="mx-6 mt-3 flex items-center gap-2 rounded-sm bg-accent-soft px-3 py-[7px] text-sm text-accent-ink"
    >
      <Lock aria-hidden="true" className="size-3.5" />
      <span>{text}</span>
    </div>
  );
}
