import {
  CalendarDays,
  CircleDot,
  GitBranch,
  SignalHigh,
  Shapes,
  Tag,
  User,
  type LucideIcon,
} from 'lucide-react';
import type { TaskProperty } from '../TaskPropertyPicker';

/** The icon of each task property, shared by menus, the sidebar and the pills. */
export const PROPERTY_ICONS: Record<TaskProperty, LucideIcon> = {
  Status: CircleDot,
  Priority: SignalHigh,
  Assignee: User,
  Type: Shapes,
  Tags: Tag,
  Due: CalendarDays,
  Parent: GitBranch,
};

/** The task keyboard shortcut of each property that works today. */
export const PROPERTY_HINTS: Partial<Record<TaskProperty, string>> = {
  Status: 'S',
  Priority: 'P',
  Assignee: 'A',
  Tags: 'L',
  Type: 'T',
  Due: 'D',
  Parent: '⇧P',
};

const LABELS: Record<TaskProperty, string> = {
  Status: 'Status',
  Priority: 'Priority',
  Assignee: 'Assignee',
  Type: 'Type',
  Tags: 'Tags',
  Due: 'Due date',
  Parent: 'Parent',
};

/** The display name of a property: "Due" reads "Due date". */
export const propertyLabel = (property: TaskProperty): string => LABELS[property];
