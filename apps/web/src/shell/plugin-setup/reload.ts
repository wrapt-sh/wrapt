import { clearClientState } from '@/data/session';

/**
 * Loads the page again after the person gave themselves access to a data class: what they may see
 * is fixed when a page starts. The server announces the change as well and the page would reload
 * a moment later (`data/realtime.ts`), in the middle of the next question; doing it at once keeps
 * that from happening. The setup goes on at the step it was at.
 */
export async function reloadPage(): Promise<void> {
  await clearClientState();
  window.location.reload();
}
