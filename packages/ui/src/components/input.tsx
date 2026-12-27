// Source: shadcn/ui input (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.input`, final override).
import { Input as BaseInput } from '@base-ui/react/input';
import { cnState } from '../lib/cn';

export type InputProps = BaseInput.Props;

/**
 * A text input. The border is `--line-control` (3:1, WCAG 1.4.11). `aria-invalid` switches it to
 * the bad colour (the accent border returns while focused, so the focus stays 3:1); show the message in `text-bad-ink` and point to it with `aria-describedby`.
 */
export function Input({ className, ...props }: InputProps) {
  return (
    <BaseInput
      data-slot="input"
      className={cnState(
        'h-control w-full min-w-0 rounded-[7px] border border-line-control bg-surface px-2.25 text-md text-fg max-md:h-11 max-md:text-[16px] outline-none placeholder:text-fg-3 hover:border-fg-3 focus:border-accent focus:[box-shadow:var(--ring-focus)] disabled:cursor-default disabled:opacity-50 read-only:bg-sunken aria-invalid:border-bad aria-invalid:focus:border-accent',
        className,
      )}
      {...props}
    />
  );
}
