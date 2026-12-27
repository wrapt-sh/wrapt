/** The server's detail of a refusal, else the message, else the fallback. */
export function errorDetail(error: unknown, fallback: string): string {
  const e = error as { problem?: { detail?: string }; message?: string } | null;
  return e?.problem?.detail ?? (e?.message && e.message !== '' ? e.message : fallback);
}
