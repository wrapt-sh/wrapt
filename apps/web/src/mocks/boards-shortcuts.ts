import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, authenticateUnsafe, object, problem } from './http';

/**
 * `GET` and `PATCH /api/v1/boards/shortcuts` for `pnpm dev:mock` and the tests: one override map
 * per person. PATCH replaces the whole map (`{}` resets), and checks the shape as the server does
 * (at most 64 entries, ids of 1 to 40 characters of `[a-z0-9-]`, chords of the grammar), not
 * conflicts.
 */

const MAX_ENTRIES = 64;
const ID = /^[a-z0-9-]{1,40}$/;

const MODIFIERS = new Set(['mod', 'ctrl', 'alt', 'shift', 'meta']);
const KEY_NAMES = new Set([
  ...['esc', 'enter', 'tab', 'space', 'backspace', 'delete', 'left', 'right', 'up', 'down'],
  ...['home', 'end', 'pageup', 'pagedown', 'insert'],
  ...Array.from({ length: 12 }, (_, i) => `f${String(i + 1)}`),
]);

/**
 * The server's chord grammar (a local copy: a mock does not import module code): modifiers
 * `mod`, `ctrl`, `alt`, `shift`, `meta`, each once, joined by `+`, then one key: a printable
 * ASCII character (not an upper-case letter, not a space), a key name or `f1` to `f12`. At most
 * 32 characters.
 */
function isValidChord(text: unknown): boolean {
  if (typeof text !== 'string' || text === '' || text.length > 32) return false;
  let modifiers: string[];
  let key: string;
  if (text === '+') {
    modifiers = [];
    key = '+';
  } else if (text.endsWith('++')) {
    modifiers = text.slice(0, -2).split('+');
    key = '+';
  } else {
    modifiers = text.split('+');
    key = modifiers.pop() ?? '';
  }
  const seen = new Set<string>();
  for (const modifier of modifiers) {
    if (!MODIFIERS.has(modifier) || seen.has(modifier)) return false;
    seen.add(modifier);
  }
  if (KEY_NAMES.has(key)) return true;
  return /^[!-~]$/.test(key) && !/[A-Z]/.test(key);
}

const saved = new Map<string, Record<string, string>>();

/** Forgets every saved map (tests). */
export function resetMockShortcuts(): void {
  saved.clear();
}

export const boardShortcutHandlers: HttpHandler[] = [
  http.get('/api/v1/boards/shortcuts', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(
      { bindings: saved.get(auth.session.userId) ?? {} },
      { headers: { 'Cache-Control': 'no-store' } },
    );
  }),

  http.patch('/api/v1/boards/shortcuts', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body: unknown = await request.json().catch(() => null);
    const bindings = object(body) ? body['bindings'] : undefined;
    const invalid = (message: string) =>
      problem(422, 'validation_failed', 'Invalid request', {
        detail: message,
        errors: [{ pointer: '/bindings', code: 'invalid', message }],
      });
    if (!object(bindings)) return invalid('bindings must be an object.');
    const entries = Object.entries(bindings);
    if (entries.length > MAX_ENTRIES) return invalid('At most 64 shortcuts.');
    for (const [id, chord] of entries) {
      if (!ID.test(id)) return invalid(`"${id}" is not a binding id.`);
      if (!isValidChord(chord)) return invalid(`"${String(chord)}" is not a chord.`);
    }
    const next = Object.fromEntries(entries) as Record<string, string>;
    saved.set(auth.session.userId, next);
    return HttpResponse.json({ bindings: next }, { headers: { 'Cache-Control': 'no-store' } });
  }),
];
