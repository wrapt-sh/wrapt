import { Icon, cn } from '@wrapt/ui';
import { ChevronLeft, Search } from 'lucide-react';
import type { ComponentProps, ReactNode } from 'react';

/*
 * The pieces the composer's popovers share (mockup `.nc-chip`, `.nc-ib` and the `.thp*` rows). The
 * widths are the mockup's: `.thp` 264, `.thp-wide` 320, `.thp-model` 380, `.thp-machine` 340,
 * `.thp-perm` 330.
 */

export const WIDTH = {
  menu: 'w-66 max-w-[calc(100vw-2rem)]',
  wide: 'w-80 max-w-[calc(100vw-2rem)]',
  model: 'w-95 max-w-[calc(100vw-2rem)]',
  machine: 'w-85 max-w-[calc(100vw-2rem)]',
  perm: 'w-82.5 max-w-[calc(100vw-2rem)]',
} as const;

/** The popover surface: the mockup's 5 px padding and 1 px gap. */
export const POP = 'gap-px p-1.25 max-h-[min(560px,70vh)] overflow-y-auto';

/**
 * The model popover's surface (mockup `.thp-model`): above its chip, aligned to its left edge,
 * never beside it, and no taller than the room there. Its model list scrolls on its own (`.thp-model
 * .thp-list`), so OpenCode's ninety models keep the tabs, search and reasoning in view.
 */
export const MODEL_POP =
  'gap-px p-1.25 max-h-[min(560px,70vh,var(--available-height))] overflow-y-auto';

/** Flips above or below its chip as the room asks, never to its side (`PopoverContent`). */
export const MODEL_COLLISION = { fallbackAxisSide: 'none' } as const;

/** A chip of the tool row (`.nc-chip`): 30 px, 13 px text. */
export const TOOL_CHIP =
  'nc-chip inline-flex h-7.5 flex-none items-center gap-1.5 rounded-lg px-2 text-md whitespace-nowrap text-fg outline-none hover:bg-hover focus-visible:bg-hover data-popup-open:bg-sunken disabled:cursor-default disabled:opacity-60 disabled:hover:bg-transparent [&>b]:font-semibold';

/** A chip of the row under the box (`.nc-meta .nc-chip`): 28 px, quieter text, medium name. */
export const META_CHIP =
  'nc-chip inline-flex h-7 min-w-0 flex-none items-center gap-1.5 rounded-lg px-2 text-sm whitespace-nowrap text-fg-2 outline-none hover:bg-hover focus-visible:bg-hover data-popup-open:bg-sunken disabled:cursor-default disabled:opacity-60 disabled:hover:bg-transparent [&>b]:font-medium [&>b]:text-fg';

/** The icon-only button of the tool row (`.nc-ib`). */
export const ICON_BUTTON =
  'grid size-7.5 flex-none place-items-center rounded-lg text-fg-2 outline-none hover:bg-hover hover:text-fg focus-visible:bg-hover data-popup-open:bg-hover data-popup-open:text-fg';

/** A selectable row (`.thp-opt`). */
export const OPT =
  'thp-opt flex min-h-7.5 w-full items-center gap-2 rounded-sm px-2.25 py-1.25 text-left text-md text-fg outline-none hover:bg-hover focus-visible:bg-hover disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent [&>svg]:flex-none';

/** A chip with the server's message for its field under it (`role="alert"`). */
export function WithError({
  error,
  children,
}: {
  error?: string | undefined;
  children: ReactNode;
}) {
  return (
    <div className="flex min-w-0 flex-col items-start">
      {children}
      {error ? (
        <p role="alert" className="px-2 text-sm text-bad-ink">
          {error}
        </p>
      ) : null}
    </div>
  );
}

/** A small heading inside a popover (`.thp-h`). */
export function PopHead({ children, id }: { children: ReactNode; id?: string }) {
  return (
    <div id={id} className="px-2.25 pt-2 pb-1 text-xs font-medium text-fg-3">
      {children}
    </div>
  );
}

export function PopSep() {
  return <div role="separator" className="-mx-1.25 my-1 h-px bg-line" />;
}

/** The sentence at the bottom of a popover (`.thp-foot`). */
export function PopFoot({ children }: { children: ReactNode }) {
  return (
    <div className="-mx-1.25 mt-1 -mb-1.25 border-t border-line px-3.5 pt-2 pb-2.25 text-xs leading-snug text-fg-3">
      {children}
    </div>
  );
}

/** A line of facts without an action (`.thp-ro`). */
export function PopRow({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div className={cn('flex items-center gap-2 px-2.25 py-1 text-sm text-fg-2', className)}>
      {children}
    </div>
  );
}

/** The grey note inside a popover (`.thp-note`). */
export function PopNote({ children }: { children: ReactNode }) {
  return (
    <div className="mx-1 my-0.5 flex items-start gap-1.75 rounded-md bg-sunken px-2.25 py-1.75 text-sm leading-snug text-fg-2">
      {children}
    </div>
  );
}

/** The search box of a popover (`.thp-search`); it takes focus when the popover opens. */
export function PopSearch({
  label,
  placeholder,
  value,
  onChange,
}: {
  label: string;
  placeholder: string;
  value: string;
  onChange: (value: string) => void;
}) {
  return (
    <label className="-mx-1.25 mb-0.5 flex items-center gap-2 border-b border-line px-3.5 pt-1 pb-2 text-fg-3">
      <Icon icon={Search} size={14} />
      <input
        // eslint-disable-next-line jsx-a11y/no-autofocus
        autoFocus
        aria-label={label}
        placeholder={placeholder}
        autoComplete="off"
        value={value}
        className="min-w-0 flex-1 bg-transparent py-1 text-md text-fg outline-none placeholder:text-fg-3"
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
    </label>
  );
}

/** The back header of a `+` panel (`.thp-back`). */
export function PopBack({ label, onBack }: { label: string; onBack: () => void }) {
  return (
    <button
      type="button"
      className="flex items-center gap-1.5 rounded-sm px-2 py-1.5 text-sm font-medium text-fg-2 outline-none hover:bg-hover hover:text-fg focus-visible:bg-hover"
      onClick={onBack}
    >
      <Icon icon={ChevronLeft} size={13} />
      {label}
    </button>
  );
}

/** A tag in a list of names (`.thp-tags .tag`). */
export function PopTags({ children }: { children: ReactNode }) {
  return <div className="flex flex-wrap gap-1 px-2.25 pb-2">{children}</div>;
}

export function PopTag({ className, ...props }: ComponentProps<'span'>) {
  return (
    <span
      className={cn(
        'inline-flex h-5 items-center rounded-sm bg-sunken px-1.5 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--color-line)]',
        className,
      )}
      {...props}
    />
  );
}

/** "Default" beside an option (`.faint`). */
export function Faint({ children }: { children: ReactNode }) {
  return <span className="text-sm text-fg-3">{children}</span>;
}
