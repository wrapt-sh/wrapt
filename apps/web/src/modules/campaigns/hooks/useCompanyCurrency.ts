import { useQuery } from '@tanstack/react-query';
import { useCurrentProject } from '@/shell/sdk';
import { currencyQuery } from '../api';

export interface CompanyCurrencyState {
  /** The company currency, or `undefined` until a read has succeeded. Never a guess. */
  currency: string | undefined;
  /** Whether the value is known, so a form that sends money may be submitted. */
  isReady: boolean;
  /** Reads it again (the forms offer it when the first read failed). */
  retry: () => void;
}

/**
 * The company currency (CMP-FR-48). USD is a default, not evidence of the setting, so there is no
 * fallback: while the first read is pending or after it failed the value is `undefined` and the
 * money forms stay disabled. A value that was fetched is kept when a later refetch is pending or
 * fails (the query keeps its last data), so a flaky read never takes it away again.
 */
export function useCompanyCurrency(): CompanyCurrencyState {
  // The read is of the current project: its key follows a project switch (M8).
  useCurrentProject();
  const query = useQuery(currencyQuery());
  const currency = query.data?.currency;
  return {
    currency,
    isReady: currency !== undefined,
    retry: () => {
      void query.refetch();
    },
  };
}

/** The line next to a disabled money form while the currency is unknown. */
export const CURRENCY_UNKNOWN_HINT =
  'The company currency is not known yet. Wait for it to load, or try again.';
