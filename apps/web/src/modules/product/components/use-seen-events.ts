import { useQuery } from '@tanstack/react-query';
import { catalogEventsQuery } from '../api';
import { isStoreUnavailable } from '../errors';

/**
 * Whether any event of the project was seen. Undefined while that is unknown; a server without
 * the analytics store has seen none.
 */
export function useSeenEvents(enabled: boolean): boolean | undefined {
  const seen = useQuery({ ...catalogEventsQuery(), enabled });
  if (seen.isError) return isStoreUnavailable(seen.error) ? false : undefined;
  return seen.data === undefined ? undefined : seen.data.length > 0;
}
