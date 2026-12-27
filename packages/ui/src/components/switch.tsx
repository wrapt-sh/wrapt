// Source: shadcn/ui switch (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.switch`, 28x16).
import { Switch as BaseSwitch } from '@base-ui/react/switch';
import { cnState } from '../lib/cn';

export type SwitchProps = BaseSwitch.Root.Props;

/**
 * An on/off switch (role `switch`, Space toggles). The track is `--line-control` (3:1 against the page, UR1 review) and turns `--fg` when on (mockup `.switch.on`); the thumb never carries the state alone: the
 * accessible name comes from a `<label>` (`htmlFor` the `id`) or `aria-label`, and the state is
 * `aria-checked`. Focus uses the base `:focus-visible` outline.
 */
export function Switch({ className, ...props }: SwitchProps) {
  return (
    <BaseSwitch.Root
      data-slot="switch"
      className={cnState(
        'inline-flex h-4 w-7 shrink-0 items-center rounded-full bg-line-control p-0.5 transition-colors duration-(--dur-fast) data-checked:bg-fg data-disabled:cursor-default data-disabled:opacity-50',
        className,
      )}
      {...props}
    >
      <BaseSwitch.Thumb
        data-slot="switch-thumb"
        className="block size-3 rounded-full bg-surface shadow-[0_1px_2px_oklch(0_0_0/0.2)] transition-transform duration-(--dur-fast) data-checked:translate-x-3 data-checked:bg-bg"
      />
    </BaseSwitch.Root>
  );
}
