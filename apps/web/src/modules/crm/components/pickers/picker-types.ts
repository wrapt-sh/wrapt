/** The props every CRM picker shares (the same contract as the Tasks pickers). */
export interface PickerBaseProps {
  /** Focus the filter field on mount (a popup that just opened). */
  focusOnOpen?: boolean | undefined;
  /** ArrowLeft in an empty filter: leave the submenu. */
  onBack?: (() => void) | undefined;
  /** Escape; when given it is stopped, otherwise it bubbles to the enclosing popup. */
  onEscape?: (() => void) | undefined;
}

/** The sentinel option value for "none" choices (no owner). */
export const NONE = '__none__';
