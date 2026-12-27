import {
  hasCommandModifier,
  isSingleKeyBinding,
  matchChord,
  parseKeys,
  type Chord,
  type KeyEventLike,
  type Platform,
} from './keys';

/**
 * Shortcut scopes (ADR-0026, plan 4.7), lowest rank first: `global`, `route:<id>`,
 * `list:<id>` | `player` | `editor`, `overlay:<id>`. Active scopes form a stack.
 */
export type Scope =
  'global' | `route:${string}` | `list:${string}` | 'player' | 'editor' | `overlay:${string}`;

const OVERLAY_RANK = 3;

/** The rank of a scope; throws for text that is not a scope. */
export function scopeRank(scope: string): number {
  if (scope === 'global') return 0;
  if (/^route:.+/.test(scope)) return 1;
  if (/^list:.+/.test(scope) || scope === 'player' || scope === 'editor') return 2;
  if (/^overlay:.+/.test(scope)) return OVERLAY_RANK;
  throw new Error(`Invalid shortcut scope ${JSON.stringify(scope)}`);
}

/** The keydown event as the registry reads it (a real `KeyboardEvent` satisfies it). */
export interface DispatchEvent extends KeyEventLike {
  isComposing?: boolean;
  repeat?: boolean;
  readonly defaultPrevented: boolean;
  target: EventTarget | null;
  preventDefault: () => void;
}

export interface ShortcutBinding {
  /** Unique id; also the key the help sheet lists it under. */
  id: string;
  /** One chord or a space-separated sequence (`'mod+k'`, `'g i'`). */
  keys: string;
  scope: Scope;
  /** The help sheet's section. */
  group: string;
  label: string;
  /** Evaluated at every key press; a false (or throwing) `when` skips the binding. */
  when?: () => boolean;
  run: (event: DispatchEvent) => void;
}

/** A registered binding as listed by `bindings()` (for the help sheet). */
export interface BindingInfo {
  id: string;
  keys: string;
  chords: readonly Chord[];
  scope: Scope;
  group: string;
  label: string;
  /** True for single-key shortcuts, the ones the off-switch disables. */
  singleKey: boolean;
}

export interface PendingSequence {
  /** The chords typed so far. */
  chords: readonly Chord[];
  /** The clock reading at the last chord. */
  since: number;
}

export interface RegistryOptions {
  platform: Platform;
  /** Injected clock in ms (`performance.now` in the app). */
  now: () => number;
  /** Whether single-key shortcuts are on (WCAG 2.1.4 off-switch); read at every key press. */
  singleKeyEnabled: () => boolean;
}

export interface ShortcutRegistry {
  /** Returns the unregister function. Throws on a malformed binding, a duplicate or a prefix clash in one scope. */
  register: (binding: ShortcutBinding) => () => void;
  /** Pushes a scope on the stack (`useShortcutScope`); returns the pop function. */
  pushScope: (scope: Scope) => () => void;
  /** Handles one keydown; true when the event started, continued or completed a binding. */
  dispatch: (event: DispatchEvent) => boolean;
  bindings: () => readonly BindingInfo[];
  /** Scopes on the stack, highest first (`global` is always active and not listed). */
  activeScopes: () => readonly Scope[];
  pending: () => PendingSequence | null;
  /** Drops a waiting sequence (the React layer calls it when the window runs out). */
  clearPending: () => void;
  subscribe: (listener: () => void) => () => void;
}

/** A sequence waits this long for its next chord. */
export const SEQUENCE_WINDOW_MS = 800;

const EDITABLE =
  'input, textarea, select, [contenteditable]:not([contenteditable="false"]), .xterm';

function isInside(target: EventTarget | null, selector: string): boolean {
  const el = target as { closest?: (selector: string) => unknown } | null;
  return typeof el?.closest === 'function' && el.closest(selector) !== null;
}

function isEditableTarget(target: EventTarget | null): boolean {
  return isInside(target, EDITABLE);
}

/** The thread console's terminal (xterm.js): Ctrl+<letter> there is a terminal control key. */
const TERMINAL = '.xterm';

const MODIFIER_KEYS = new Set([
  'Shift',
  'Control',
  'Alt',
  'Meta',
  'AltGraph',
  'CapsLock',
  'NumLock',
  'ScrollLock',
  'Fn',
  'Hyper',
  'Super',
  'OS',
  'Dead',
  'Process',
  'Unidentified',
]);

interface Registered {
  spec: ShortcutBinding;
  chords: Chord[];
  singleKey: boolean;
  /** Canonical chord signatures, to compare bindings across spellings (`mod+k`, `ctrl+k`). */
  signature: string[];
  rank: number;
}

interface ScopeEntry {
  token: number;
  scope: Scope;
  rank: number;
}

/**
 * The shortcut registry (plan 4.7). Pure: no React, no `document`; the clock is injected.
 *
 * Resolution: a chord collects the eligible bindings that match it, both complete one-chord
 * bindings and sequence starts, from every active scope. The scope with the highest order (rank,
 * then latest pushed within a rank) among them decides: a complete binding runs, a sequence start
 * waits for its next chord (and a lower scope's single binding on that chord does not run).
 * Eligible means: the scope is active; the key press is not blocked by an overlay (below the
 * topmost overlay only `mod+k`, `mod+j` and `esc` pass); a text field target allows only chords
 * with `mod`/`ctrl`/`alt`/`meta` and `esc`; inside the thread console (`.xterm`) Ctrl+J is the
 * terminal's line feed, so `mod+j` does not fire there where Ctrl is the modifier (home-launchpad
 * E14); single-key bindings are on; `when` is true.
 */
export function createShortcutRegistry(options: RegistryOptions): ShortcutRegistry {
  const { platform, now, singleKeyEnabled } = options;
  const registered = new Map<string, Registered>();
  const scopes: ScopeEntry[] = [];
  const listeners = new Set<() => void>();
  let nextToken = 0;
  let pending: { chords: Chord[]; candidates: Registered[]; since: number } | null = null;
  let snapshot: readonly BindingInfo[] = [];
  let activeSnapshot: readonly Scope[] = [];

  const emit = () => {
    for (const listener of [...listeners]) listener();
  };

  const rebuildBindings = () => {
    snapshot = [...registered.values()].map((r) => ({
      id: r.spec.id,
      keys: r.spec.keys,
      chords: r.chords,
      scope: r.spec.scope,
      group: r.spec.group,
      label: r.spec.label,
      singleKey: r.singleKey,
    }));
  };
  const rebuildScopes = () => {
    activeSnapshot = orderedEntries().map((e) => e.scope);
  };

  /** Pushed scopes, highest rank first, latest pushed first within a rank. */
  const orderedEntries = (): ScopeEntry[] =>
    [...scopes].sort((a, b) => b.rank - a.rank || b.token - a.token);

  /** The order of a scope in the stack (higher wins); undefined when it is not active. */
  const orderOf = (scope: Scope): number | undefined => {
    if (scope === 'global') return -1;
    let best: ScopeEntry | undefined;
    for (const entry of scopes) {
      if (entry.scope !== scope) continue;
      if (!best || entry.token > best.token) best = entry;
    }
    return best ? best.rank * 1_000_000 + best.token : undefined;
  };

  const topOverlayOrder = (): number | undefined => {
    let best: number | undefined;
    for (const entry of scopes) {
      if (entry.rank !== OVERLAY_RANK) continue;
      const order = entry.rank * 1_000_000 + entry.token;
      if (best === undefined || order > best) best = order;
    }
    return best;
  };

  const signatureOf = (chord: Chord): string =>
    [
      chord.ctrl || (chord.mod && platform === 'other'),
      chord.meta || (chord.mod && platform === 'mac'),
      chord.alt,
      chord.shift,
      chord.key,
    ].join(',');

  const isMod = (chord: Chord, key: string): boolean =>
    chord.mod && chord.key === key && !chord.ctrl && !chord.alt && !chord.shift && !chord.meta;
  const isEsc = (chord: Chord): boolean =>
    chord.named &&
    chord.key === 'esc' &&
    !chord.mod &&
    !chord.ctrl &&
    !chord.alt &&
    !chord.shift &&
    !chord.meta;
  /** The palette (`mod+k`), Ask from anywhere (`mod+j`, home-launchpad E14) and `esc`. */
  const passesOverlays = (chord: Chord): boolean =>
    isMod(chord, 'k') || isMod(chord, 'j') || isEsc(chord);
  /** Ctrl+J, however it is spelled here (`mod+j` where Ctrl is the modifier, or `ctrl+j`). */
  const ctrlJ = signatureOf(parseKeys('ctrl+j')[0] as Chord);
  const isCtrlJ = (chord: Chord): boolean => signatureOf(chord) === ctrlJ;

  /** Whether `reg` may react to the chord at `index` of the key press. */
  const eligible = (reg: Registered, index: number, event: DispatchEvent): boolean => {
    const order = orderOf(reg.spec.scope);
    if (order === undefined) return false;
    const chord = reg.chords[index];
    if (!chord) return false;
    const overlay = topOverlayOrder();
    if (overlay !== undefined && order < overlay) {
      // Below the topmost overlay only mod+k, mod+j and esc pass.
      if (reg.chords.length !== 1 || !passesOverlays(chord)) return false;
    }
    if (isEditableTarget(event.target) && !hasCommandModifier(chord) && !isEsc(chord)) return false;
    // Ctrl+J is the terminal's line feed: the event is left to it, not prevented.
    if (isCtrlJ(chord) && isInside(event.target, TERMINAL)) return false;
    if (reg.singleKey && !singleKeyEnabled()) return false;
    if (reg.spec.when) {
      try {
        if (!reg.spec.when()) return false;
      } catch {
        return false;
      }
    }
    return true;
  };

  const setPending = (next: typeof pending) => {
    pending = next;
    emit();
  };

  const best = (list: Registered[]): Registered | undefined => {
    let top: Registered | undefined;
    let topOrder = -Infinity;
    for (const reg of list) {
      const order = orderOf(reg.spec.scope) ?? -Infinity;
      if (order > topOrder) {
        top = reg;
        topOrder = order;
      }
    }
    return top;
  };

  const consume = (event: DispatchEvent) => {
    event.preventDefault();
  };

  /** Handles a chord with no sequence pending: runs a binding, starts a sequence or does nothing. */
  const dispatchFirst = (event: DispatchEvent): boolean => {
    const matches = [...registered.values()].filter(
      (reg) =>
        reg.chords[0] !== undefined &&
        matchChord(reg.chords[0], event, platform) &&
        eligible(reg, 0, event),
    );
    const top = best(matches);
    if (!top) return false;
    if (top.chords.length === 1) {
      consume(event);
      top.spec.run(event);
      return true;
    }
    if (event.repeat === true) return false;
    consume(event);
    setPending({
      chords: [top.chords[0] as Chord],
      candidates: matches.filter((reg) => reg.chords.length > 1),
      since: now(),
    });
    return true;
  };

  const dispatch = (event: DispatchEvent): boolean => {
    if (event.defaultPrevented) return false;
    if (event.isComposing === true) return false;
    if (MODIFIER_KEYS.has(event.key)) return false;

    if (pending && now() - pending.since > SEQUENCE_WINDOW_MS) setPending(null);

    if (pending) {
      if (event.repeat === true) return false;
      const index = pending.chords.length;
      const matches = pending.candidates.filter(
        (reg) =>
          reg.chords[index] !== undefined &&
          matchChord(reg.chords[index], event, platform) &&
          eligible(reg, index, event),
      );
      const top = best(matches);
      if (!top) {
        // A chord that continues nothing drops the sequence and counts as a first chord.
        setPending(null);
        return dispatchFirst(event);
      }
      consume(event);
      if (top.chords.length === index + 1) {
        setPending(null);
        top.spec.run(event);
        return true;
      }
      setPending({
        chords: [...pending.chords, top.chords[index] as Chord],
        candidates: matches.filter((reg) => reg.chords.length > index + 1),
        since: now(),
      });
      return true;
    }

    return dispatchFirst(event);
  };

  return {
    register: (spec) => {
      const rank = scopeRank(spec.scope);
      const chords = parseKeys(spec.keys);
      if (registered.has(spec.id)) {
        throw new Error(`Shortcut id ${JSON.stringify(spec.id)} is already registered`);
      }
      const signature = chords.map(signatureOf);
      for (const other of registered.values()) {
        if (other.spec.scope !== spec.scope) continue;
        const shorter = Math.min(other.signature.length, signature.length);
        const samePrefix =
          signature.slice(0, shorter).join(' ') === other.signature.slice(0, shorter).join(' ');
        if (!samePrefix) continue;
        if (other.signature.length === signature.length) {
          throw new Error(
            `Shortcut ${JSON.stringify(spec.keys)} is already bound in scope ${spec.scope} (by ${JSON.stringify(other.spec.id)})`,
          );
        }
        throw new Error(
          `Shortcut ${JSON.stringify(spec.keys)} clashes with the sequence ${JSON.stringify(
            other.signature.length > signature.length ? other.spec.keys : spec.keys,
          )} in scope ${spec.scope}: a chord cannot be both a binding and the start of a sequence`,
        );
      }
      const reg: Registered = {
        spec,
        chords,
        singleKey: isSingleKeyBinding(chords),
        signature,
        rank,
      };
      registered.set(spec.id, reg);
      rebuildBindings();
      emit();
      return () => {
        if (registered.get(spec.id) !== reg) return;
        registered.delete(spec.id);
        if (pending?.candidates.includes(reg)) pending = null;
        rebuildBindings();
        emit();
      };
    },
    pushScope: (scope) => {
      const entry: ScopeEntry = { token: nextToken++, scope, rank: scopeRank(scope) };
      scopes.push(entry);
      rebuildScopes();
      emit();
      return () => {
        const at = scopes.indexOf(entry);
        if (at < 0) return;
        scopes.splice(at, 1);
        rebuildScopes();
        emit();
      };
    },
    dispatch,
    bindings: () => snapshot,
    activeScopes: () => activeSnapshot,
    pending: () => pending,
    clearPending: () => {
      if (pending) setPending(null);
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}
