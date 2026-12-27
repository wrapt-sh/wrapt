import { Checkbox as BaseCheckbox } from '@base-ui/react/checkbox';
import { Check, Minus } from 'lucide-react';
import { cnState } from '../lib/cn';

export type CheckboxProps = BaseCheckbox.Root.Props;

/** A tri-state checkbox. Name it with a label pointing to its id or with aria-label. */
export function Checkbox({ className, indeterminate, ...props }: CheckboxProps) {
  return (
    <BaseCheckbox.Root
      {...props}
      indeterminate={indeterminate}
      data-slot="checkbox"
      className={cnState(
        'inline-flex size-4 shrink-0 items-center justify-center rounded-xs border border-line-control bg-surface text-on-primary transition-colors duration-(--dur-fast) data-checked:border-primary data-checked:bg-primary data-indeterminate:border-primary data-indeterminate:bg-primary data-disabled:cursor-default data-disabled:opacity-50 aria-invalid:border-bad',
        className,
      )}
    >
      <BaseCheckbox.Indicator data-slot="checkbox-indicator">
        {indeterminate ? (
          <Minus aria-hidden="true" className="size-3" />
        ) : (
          <Check aria-hidden="true" className="size-3" />
        )}
      </BaseCheckbox.Indicator>
    </BaseCheckbox.Root>
  );
}
