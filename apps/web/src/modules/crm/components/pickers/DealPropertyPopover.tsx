import { Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useState, type ReactElement } from 'react';
import { CompanyPicker, type CompanyPickerProps } from './CompanyPicker';
import { dealPropertyLabel } from './deal-property-meta';
import { NextActionPicker, type NextActionPickerProps } from './NextActionPicker';
import { OwnerPicker, type OwnerPickerProps } from './OwnerPicker';
import type { PickerBaseProps } from './picker-types';
import { StagePicker, type StagePickerProps } from './StagePicker';

interface PopoverBase {
  /** The trigger element (a button or pill); it is rendered as the popover trigger. */
  children: ReactElement;
  /** Controlled open state; the popover keeps its own when omitted. */
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
  side?: 'top' | 'bottom' | 'left' | 'right' | undefined;
  align?: 'start' | 'center' | 'end' | undefined;
}

type Picked<P extends PickerBaseProps> = Omit<P, keyof PickerBaseProps>;

export type DealPropertyPopoverProps = PopoverBase &
  (
    | ({ property: 'Stage' } & Picked<StagePickerProps>)
    | ({ property: 'Owner' } & Picked<OwnerPickerProps>)
    | ({ property: 'NextAction' } & Picked<NextActionPickerProps>)
    | ({ property: 'Company' } & Picked<CompanyPickerProps>)
  );

/**
 * A popover around the picker of one deal property. It closes after every pick; Escape closes it
 * too.
 */
export function DealPropertyPopover(props: DealPropertyPopoverProps) {
  const { children, open: controlledOpen, onOpenChange, side, align } = props;
  const [innerOpen, setInnerOpen] = useState(false);
  const open = controlledOpen ?? innerOpen;
  const setOpen = (next: boolean) => {
    setInnerOpen(next);
    onOpenChange?.(next);
  };
  const common = {
    focusOnOpen: true,
    onEscape: () => {
      setOpen(false);
    },
  };
  const picker = (() => {
    switch (props.property) {
      case 'Stage':
        return (
          <StagePicker
            stages={props.stages}
            current={props.current}
            onPick={(key) => {
              props.onPick(key);
              setOpen(false);
            }}
            {...common}
          />
        );
      case 'Owner':
        return (
          <OwnerPicker
            ownerId={props.ownerId}
            knownPeople={props.knownPeople}
            onPick={(id) => {
              props.onPick(id);
              setOpen(false);
            }}
            {...common}
          />
        );
      case 'NextAction':
        return (
          <NextActionPicker
            hasCurrent={props.hasCurrent}
            today={props.today}
            allowCustom={props.allowCustom}
            onPick={(choice) => {
              props.onPick(choice);
              setOpen(false);
            }}
            {...common}
          />
        );
      case 'Company':
        return (
          <CompanyPicker
            value={props.value}
            onPick={(key) => {
              props.onPick(key);
              setOpen(false);
            }}
            {...common}
          />
        );
    }
  })();
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger render={children} />
      <PopoverContent
        aria-label={dealPropertyLabel(props.property)}
        className="w-56 gap-0 p-0"
        initialFocus={true}
        {...(side ? { side } : {})}
        {...(align ? { align } : {})}
      >
        {picker}
      </PopoverContent>
    </Popover>
  );
}
