/** The command that attaches the person's own terminal to a thread's tmux session (ADR-0053). */
export const connectCommand = (threadKey: string): string => `wrapt thread ssh ${threadKey}`;
