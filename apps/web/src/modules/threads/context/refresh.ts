/** What the refresh needs to know about the realtime connection. */
export interface RefreshState {
  /** The socket is open, so the realtime stream keeps the chat history current. */
  streamLive: boolean;
}

/**
 * Which cached queries a threads write refreshes: everything of the module. While the realtime
 * stream is live the chat history (`[threads, aux, chat.history, key]`), a full download that
 * the stream already keeps current, is left alone; without the socket it is refetched as before.
 */
export function isThreadsRefreshTarget(
  query: { queryKey: readonly unknown[] },
  { streamLive }: RefreshState,
): boolean {
  const [module, kind, name] = query.queryKey;
  return module === 'threads' && !(streamLive && kind === 'aux' && name === 'chat.history');
}
