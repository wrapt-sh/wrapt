import { addDays, localDate, shortDate } from '../../model/dates';

export interface DueChoice {
  /** The option value. */
  value: 'today' | 'tomorrow' | 'next_monday' | 'next_week' | 'none';
  label: string;
  /** The calendar date it sets, or null for "No due date". */
  date: string | null;
}

/** The Monday after `date`: a Monday itself moves a full week on. */
export function nextMonday(date: string): string {
  const weekday = new Date(`${date}T00:00:00Z`).getUTCDay();
  return addDays(date, (8 - weekday) % 7 || 7);
}

/** The quick due-date choices, computed in the viewer's zone. */
export function dueChoices(now: Date, zone: string): DueChoice[] {
  const today = localDate(now, zone);
  return [
    { value: 'today', label: 'Today', date: today },
    { value: 'tomorrow', label: 'Tomorrow', date: addDays(today, 1) },
    { value: 'next_monday', label: 'Next Monday', date: nextMonday(today) },
    { value: 'next_week', label: 'In one week', date: addDays(today, 7) },
    { value: 'none', label: 'No due date', date: null },
  ];
}

export const dueHint = (choice: DueChoice): string | undefined =>
  choice.date === null ? undefined : shortDate(choice.date);
