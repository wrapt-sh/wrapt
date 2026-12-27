export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : typeof error === 'string' ? error : 'Agent operation failed';
}

// Protocol input and agent environments must never be copied into diagnostics.
export function logFailure(code: string): void {
  process.stderr.write(`wrapt-agent-driver: ${code}\n`);
}
