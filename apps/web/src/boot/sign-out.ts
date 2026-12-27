import { clearClientState, sessionStore, type SessionStore } from '@/data/session';
import { browserPush, type PushBrowser } from '@/data/push-browser';
import { appLocation, type LocationAdapter } from './location';

export interface SignOutOptions {
  location?: LocationAdapter;
  session?: SessionStore;
  /** In `mock` mode (D22) the sign-out is a `fetch`; defaults to `import.meta.env.MODE === 'mock'`. */
  mock?: boolean;
  fetch?: typeof fetch;
  /** Tests: replaces `form.submit()`. */
  submitForm?: (form: HTMLFormElement) => void;
  document?: Document;
  /** Tests: the browser's push surface (OS3f); defaults to the real one. */
  push?: PushBrowser;
}

/** Longest the sign-out waits for the device to leave push; it never blocks longer. */
const PUSH_REMOVE_MS = 4000;

/**
 * Takes this device off push (OS3f): the server forgets the endpoint while the session and CSRF
 * token still exist, and the browser drops its subscription. The two start together, so a stalled
 * removal request never keeps the browser subscribed. Any failure, or no push support, is
 * ignored: signing out always goes on.
 */
async function leavePush(push: PushBrowser, doFetch: typeof fetch, csrf: string): Promise<void> {
  try {
    if (!push.supported()) return;
    const subscription = await push.current();
    if (!subscription) return;
    let removal: Promise<unknown>;
    try {
      removal = doFetch('/api/v1/me/push-subscriptions:remove', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
        credentials: 'same-origin',
        body: JSON.stringify({ endpoint: subscription.endpoint }),
      });
    } catch (error) {
      removal = Promise.reject(error instanceof Error ? error : new Error('fetch failed'));
    }
    const unsubscribed = push.unsubscribe();
    await Promise.allSettled([removal, unsubscribed]);
  } catch {
    // Best effort: the server also drops a stale endpoint when the push service reports it gone.
  }
}

/**
 * Signs out (plan D6): empties the client's state, then ends the server session. In production
 * modes it submits a real `<form method="post" action="/auth/logout">` with the CSRF token in the
 * `csrf` field, so the browser follows the server's redirect to `/auth/login` and receives the
 * cookie-clearing response itself. In `mock` mode (no server, D22) it posts with `fetch` and goes
 * to `/auth/login` (the mock sign-in page).
 */
export async function signOut({
  location = appLocation(),
  session = sessionStore,
  mock = import.meta.env.MODE === 'mock',
  fetch: doFetch = (input, init) => globalThis.fetch(input, init),
  submitForm = (form) => {
    form.submit();
  },
  document: doc = globalThis.document,
  push = browserPush,
}: SignOutOptions = {}): Promise<void> {
  // The token is read before the state is cleared: clearing resets the session store.
  const csrf = session.getState().csrfToken ?? '';
  // While the session and the CSRF token still exist (before the logout), best effort.
  let timer: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    leavePush(push, doFetch, csrf),
    new Promise<void>((resolve) => {
      timer = setTimeout(resolve, PUSH_REMOVE_MS);
    }),
  ]);
  clearTimeout(timer);
  await clearClientState({ store: session });
  if (mock) {
    try {
      await doFetch('/auth/logout', {
        method: 'POST',
        headers: { 'X-CSRF-Token': csrf },
        credentials: 'same-origin',
      });
    } catch {
      // The mock session is tab-local; the sign-in page is shown either way.
    }
    location.assign('/auth/login');
    return;
  }
  const form = doc.createElement('form');
  form.method = 'post';
  form.action = '/auth/logout';
  form.hidden = true;
  const field = doc.createElement('input');
  field.type = 'hidden';
  field.name = 'csrf';
  field.value = csrf;
  form.append(field);
  doc.body.append(form);
  submitForm(form);
}
