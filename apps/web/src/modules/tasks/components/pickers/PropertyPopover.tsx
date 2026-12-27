import { Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useState, type ReactElement } from 'react';
import type { Person } from '../../model/people';
import type { TaskSummary } from '../../types';
import type { TaskProperty } from '../TaskPropertyPicker';
import { AssigneeList } from './AssigneeList';
import { ViewerDuePicker } from './DuePicker';
import { ParentPicker } from './ParentPicker';
import type { ApplyProperty } from './picker-types';
import { PriorityPicker } from './PriorityPicker';
import { propertyLabel } from './property-meta';
import { StatusPicker } from './StatusPicker';
import { TagsPicker } from './TagsPicker';
import { TypePicker } from './TypePicker';

export interface PropertyPopoverProps {
  property: TaskProperty;
  task: TaskSummary;
  viewer: Person;
  onApply: ApplyProperty;
  /** The trigger element (a button or pill); it is rendered as the popover trigger. */
  children: ReactElement;
  /** Controlled open state; the popover keeps its own when omitted. */
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
  side?: 'top' | 'bottom' | 'left' | 'right' | undefined;
  align?: 'start' | 'center' | 'end' | undefined;
}

/**
 * A popover around the picker of one property. It closes after a single-value pick (and after
 * the cancel reason) but stays open for Tags, whose toggles apply one by one.
 */
export function PropertyPopover({
  property,
  task,
  viewer,
  onApply,
  children,
  open: controlledOpen,
  onOpenChange,
  side,
  align,
}: PropertyPopoverProps) {
  const [innerOpen, setInnerOpen] = useState(false);
  const open = controlledOpen ?? innerOpen;
  const setOpen = (next: boolean) => {
    setInnerOpen(next);
    onOpenChange?.(next);
  };
  const apply: ApplyProperty = (fields, body) => {
    if (body) onApply(fields, body);
    else onApply(fields);
    if (property !== 'Tags') setOpen(false);
  };
  const common = {
    onApply: apply,
    focusOnOpen: true,
    onEscape: () => {
      setOpen(false);
    },
  };
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger render={children} />
      <PopoverContent
        aria-label={propertyLabel(property)}
        className="w-56 gap-0 p-0"
        initialFocus={true}
        {...(side ? { side } : {})}
        {...(align ? { align } : {})}
      >
        {property === 'Status' && <StatusPicker task={task} {...common} />}
        {property === 'Priority' && <PriorityPicker task={task} {...common} />}
        {property === 'Assignee' && <AssigneeList task={task} viewer={viewer} {...common} />}
        {property === 'Type' && <TypePicker task={task} {...common} />}
        {property === 'Tags' && <TagsPicker task={task} {...common} />}
        {property === 'Due' && <ViewerDuePicker task={task} {...common} />}
        {property === 'Parent' && <ParentPicker task={task} {...common} />}
      </PopoverContent>
    </Popover>
  );
}
