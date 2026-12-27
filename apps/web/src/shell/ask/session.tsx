import { createContext, use, type ReactNode } from 'react';
import { useCurrentProject } from '@/shell/projects/selectors';
import { useAsk, type AskSession } from './use-ask';

const AskSessionContext = createContext<AskSession | null>(null);

/**
 * Home's Ask conversation (plan HL6): one `useAsk` for the box's Ask mode and the answer card. It
 * lives above the box, so switching to *Start a thread* and back keeps the answer.
 */
export function AskSessionProvider({ children }: { children: ReactNode }) {
  const session = useAsk(useCurrentProject()?.slug);
  return <AskSessionContext value={session}>{children}</AskSessionContext>;
}

/** The Ask conversation of the screen; `undefined` outside a provider. */
export function useAskSession(): AskSession | undefined {
  return use(AskSessionContext) ?? undefined;
}
