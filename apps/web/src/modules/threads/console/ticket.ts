import { toApiError } from '@wrapt/api-client/query';
import { ConsoleTicketError, type GetTicket } from '@wrapt/media/console';
import { moduleRequest } from '@/shell/sdk';

/**
 * The browser console is AG4's `<Console>` (ADR-0053). It reuses the shell's API client for the
 * ticket, so the CSRF header, `Harness-Client` and the sign-in-again callback behave as for any
 * module call. The role decides read-only: the server answers a viewer with a read-only ticket and
 * the console shows its own "Read-only" mark. Module-level so the identity is stable across renders
 * (the console reconnects when `getTicket` changes). A refusal keeps the server's words: the console
 * shows them where there is no terminal.
 */
export const getTicket: GetTicket = async (key) => {
  const result = await moduleRequest<Awaited<ReturnType<GetTicket>>>(
    'POST',
    '/api/v1/threads/{key}/console/ticket',
    { pathParams: { key }, body: { kind: 'console' } },
  );
  if (result.data === undefined || !result.response.ok)
    throw new ConsoleTicketError(result.response.status, toApiError(result).problem?.detail);
  return result.data;
};
