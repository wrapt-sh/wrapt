import { useLayoutEffect, useRef } from 'react';
import type { ShortcutBinding } from '@/shell/sdk';
import { chordSignature, detectPlatform, eventToChord, parseChord } from './chord';

/*
 * A small stand-in for the shell's shortcut registry, for the module's own tests. A module reaches
 * the registry only through `@/shell/sdk` (`useShortcut`, `useShortcuts`, `useShortcutScope`), and
 * its tests may not import the real provider, so each test file replaces those three hooks with the
 * ones below (`vi.mock('@/shell/sdk', ...)`, see `fakeShortcutSdk`). It keeps the rules the board
 * relies on: a binding runs only while its scope is active, the topmost overlay scope blocks every
 * lower scope except `mod+k` and `esc`, a text field keeps its plain keys, `when` is asked at each
 * press, a handled (`defaultPrevented`) key is skipped, and a duplicate id or chord in one scope
 * throws. The real registry, with its sequences and single-key switch, is covered by the shell's
 * own tests.
 */

interface Entry {
  binding: ShortcutBinding;
  signature: string | null;
}

interface ScopeEntry {
  token: number;
  scope: string;
}

let entries: Entry[] = [];
let scopes: ScopeEntry[] = [];
let nextToken = 0;

const isOverlay = (scope: string): boolean => scope.startsWith('overlay:');
const rank = (scope: string): number => (isOverlay(scope) ? 2 : 1);

/** The order of a scope on the stack (higher wins); undefined when it is not active. */
function orderOf(scope: string): number | undefined {
  if (scope === 'global') return -1;
  let best: ScopeEntry | undefined;
  for (const entry of scopes) {
    if (entry.scope === scope && (best === undefined || entry.token > best.token)) best = entry;
  }
  return best === undefined ? undefined : rank(best.scope) * 1_000_000 + best.token;
}

function topOverlayOrder(): number | undefined {
  let best: number | undefined;
  for (const entry of scopes) {
    if (!isOverlay(entry.scope)) continue;
    const order = rank(entry.scope) * 1_000_000 + entry.token;
    if (best === undefined || order > best) best = order;
  }
  return best;
}

const FIELD = 'input, textarea, select, [contenteditable]:not([contenteditable="false"])';

/** Handles one key press the way the registry does; true when a binding ran. */
export function dispatchKey(event: KeyboardEvent): boolean {
  if (event.defaultPrevented || event.isComposing) return false;
  const platform = detectPlatform();
  const chord = eventToChord(event, platform);
  if (chord === null) return false;
  const signature = chordSignature(chord, platform);
  const isEsc = chord === 'esc';
  const isModK = chord === 'mod+k';
  const target = event.target;
  const inField = target instanceof Element && target.closest(FIELD) !== null;
  const command = event.ctrlKey || event.altKey || event.metaKey;
  const overlay = topOverlayOrder();
  let top: Entry | undefined;
  let topOrder = -Infinity;
  for (const entry of entries) {
    if (entry.signature === null || entry.signature !== signature) continue;
    const order = orderOf(entry.binding.scope);
    if (order === undefined) continue;
    if (overlay !== undefined && order < overlay && !isEsc && !isModK) continue;
    if (inField && !command && !isEsc) continue;
    try {
      if (entry.binding.when?.() === false) continue;
    } catch {
      continue;
    }
    if (order > topOrder) {
      top = entry;
      topOrder = order;
    }
  }
  if (top === undefined) return false;
  event.preventDefault();
  top.binding.run(event);
  return true;
}

/** Presses a key: fires a real `keydown` that the installed listener dispatches. */
export function pressKey(init: KeyboardEventInit, target: Element = document.body): void {
  target.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }));
}

/** The scopes now on the stack, oldest first (tests). */
export const activeScopes = (): string[] => scopes.map((entry) => entry.scope);

function register(binding: ShortcutBinding): () => void {
  if (parseChord(binding.keys) === null)
    throw new Error(`Bad chord ${JSON.stringify(binding.keys)}`);
  const platform = detectPlatform();
  const signature = chordSignature(binding.keys, platform);
  for (const other of entries) {
    if (other.binding.id === binding.id) throw new Error(`Shortcut id ${binding.id} is registered`);
    if (other.binding.scope === binding.scope && other.signature === signature) {
      throw new Error(
        `Shortcut ${JSON.stringify(binding.keys)} is already bound in ${binding.scope}`,
      );
    }
  }
  const entry: Entry = { binding, signature };
  entries.push(entry);
  return () => {
    entries = entries.filter((e) => e !== entry);
  };
}

/** Forgets every binding and scope, and listens on `document`; call from `beforeEach`. Returns the stop function. */
export function installFakeShortcutSdk(): () => void {
  entries = [];
  scopes = [];
  const listener = (event: KeyboardEvent): void => {
    dispatchKey(event);
  };
  document.addEventListener('keydown', listener);
  return () => {
    document.removeEventListener('keydown', listener);
    entries = [];
    scopes = [];
  };
}

const signatureOfBinding = (b: ShortcutBinding): string =>
  [b.id, b.keys, b.scope, b.group, b.label, b.when ? 'when' : ''].join('\u0000');

function useShortcuts(bindings: readonly ShortcutBinding[]): void {
  const latest = useRef(bindings);
  useLayoutEffect(() => {
    latest.current = bindings;
  });
  const key = bindings.map(signatureOfBinding).join('\n');
  useLayoutEffect(() => {
    const offs = latest.current.map((binding) => {
      const current = (): ShortcutBinding | undefined =>
        latest.current.find((b) => b.id === binding.id);
      return register({
        ...binding,
        ...(binding.when ? { when: () => current()?.when?.() ?? false } : {}),
        run: (event) => {
          current()?.run(event);
        },
      });
    });
    return () => {
      for (const off of offs) off();
    };
  }, [key]);
}

function useShortcut(binding: ShortcutBinding): void {
  useShortcuts([binding]);
}

function useShortcutScope(scope: string, active = true): void {
  useLayoutEffect(() => {
    if (!active) return;
    const entry: ScopeEntry = { token: nextToken++, scope };
    scopes.push(entry);
    return () => {
      scopes = scopes.filter((e) => e !== entry);
    };
  }, [scope, active]);
}

/** The three registry hooks, to spread over `@/shell/sdk` in a test file's `vi.mock`. */
export const fakeShortcutSdk = { useShortcut, useShortcuts, useShortcutScope };
