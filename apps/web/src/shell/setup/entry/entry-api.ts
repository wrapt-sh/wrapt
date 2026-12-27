import { isLoopbackHost } from '../loopback';

/** What the visitor types before there is an account: the setup code, and a team's address. */

/** The text of a refused setup code (plan D3). It names no command. */
export const BAD_CODE_TEXT =
  'This code is not valid or has expired. Use the setup code printed when Wrapt started. Codes last 24 hours; starting Wrapt again prints a new one.';

/** The text of a Join address that is this instance itself (plan D4). */
export const OWN_ADDRESS_TEXT =
  'This is the new Wrapt on this address. Choose Set up a new Wrapt instead.';

/** The text of a Join address that is no address. */
export const BAD_ADDRESS_TEXT =
  "Enter the invite link from your email, or your team's address starting with https://.";

/**
 * The setup token of what was pasted: the bare `wsetup_…` code, or the whole printed link, from
 * which the part after `#token=` is taken. Whitespace is dropped (a code wrapped by a terminal).
 */
export function setupCodeFrom(input: string): string {
  const value = input.trim();
  const at = value.indexOf('#token=');
  const raw = at === -1 ? value : value.slice(at + '#token='.length).split('&')[0];
  const token = raw ?? '';
  try {
    return decodeURIComponent(token).replace(/\s+/g, '');
  } catch {
    return token.replace(/\s+/g, '');
  }
}

/** Where Continue on the Join card goes. */
export type JoinTarget = { kind: 'go'; url: string } | { kind: 'own' } | { kind: 'invalid' };

/**
 * Reads the Join address (plan D4): an absolute URL, `https:` or `http:` with a loopback host;
 * this instance's own origin is refused. A bare address gets `https://` (`http://` on loopback).
 * The invite link keeps its fragment, so the team's own invite page takes over there.
 */
export function joinTarget(value: string, ownOrigin: string): JoinTarget {
  const text = value.trim();
  if (text === '') return { kind: 'invalid' };
  let url: URL;
  try {
    if (text.includes('://')) {
      url = new URL(text);
    } else {
      const loopback = isLoopbackHost(new URL(`http://${text}`).hostname);
      url = new URL(`${loopback ? 'http' : 'https'}://${text}`);
    }
  } catch {
    return { kind: 'invalid' };
  }
  const allowed =
    url.protocol === 'https:' || (url.protocol === 'http:' && isLoopbackHost(url.hostname));
  if (!allowed) return { kind: 'invalid' };
  if (url.origin === ownOrigin) return { kind: 'own' };
  return { kind: 'go', url: url.href };
}
