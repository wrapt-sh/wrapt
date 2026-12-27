import { Building2, CalendarClock, Layers, User, type LucideIcon } from 'lucide-react';

export type DealProperty = 'Stage' | 'Owner' | 'NextAction' | 'Company';

/** The icon of each deal property, shared by menus, the deal page and the new-deal window. */
export const DEAL_PROPERTY_ICONS: Record<DealProperty, LucideIcon> = {
  Stage: Layers,
  Owner: User,
  NextAction: CalendarClock,
  Company: Building2,
};

/** The board shortcut of each property that works today; Company has none. */
export const DEAL_PROPERTY_HINTS: Partial<Record<DealProperty, string>> = {
  Stage: 'S',
  Owner: 'A',
  NextAction: 'N',
};

const LABELS: Record<DealProperty, string> = {
  Stage: 'Stage',
  Owner: 'Owner',
  NextAction: 'Next action',
  Company: 'Company',
};

/** The display name of a property: "NextAction" reads "Next action". */
export const dealPropertyLabel = (property: DealProperty): string => LABELS[property];
