import { createContext, use, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { inboxCountsQuery, type InboxCounts } from '@/shell/inbox/api';
import { useShellServices } from '@/shell/services';

const CountsContext = createContext<InboxCounts | undefined>(undefined);
/** One observer for every signed-in frame; errors deliberately have no frame UI or toast. */
export function InboxCountsProvider({ children }: { children: ReactNode }) {
  const { api } = useShellServices();
  const counts = useQuery(inboxCountsQuery(api));
  return <CountsContext value={counts.isError ? undefined : counts.data}>{children}</CountsContext>;
}
export function useInboxCounts() {
  return use(CountsContext);
}
