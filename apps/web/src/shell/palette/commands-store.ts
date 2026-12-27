import { createContext, useContext, useLayoutEffect, useRef } from 'react';
import { create } from 'zustand';
import type { Command } from '../sdk/manifest';

/** Throws in development when two commands share an id (C16: ids are unique, `<module>.<name>`). */
export function assertUniqueCommandIds(commands: readonly Command[], where: string): void {
  if (!import.meta.env.DEV) return;
  const seen = new Set<string>();
  for (const command of commands) {
    if (seen.has(command.id)) {
      throw new Error(`Duplicate command id "${command.id}" (${where})`);
    }
    seen.add(command.id);
  }
}

interface Registration {
  token: number;
  /** Read at palette time, so the commands see the latest closures of their component. */
  read: () => readonly Command[];
  ids: readonly string[];
}

export interface CommandStoreState {
  registrations: readonly Registration[];
  /** Bumped on every render of a host of `useCommand`: its commands may have changed. */
  revision: number;
  touch: () => void;
  register: (read: () => readonly Command[], ids: readonly string[]) => () => void;
}

let nextToken = 0;

/**
 * Contextual commands registered with `useCommand`, for the life of their component. Internal to
 * the palette: not part of the SDK, and hosts must not subscribe to it.
 */
export const useCommandStore = create<CommandStoreState>()((set, get) => ({
  registrations: [],
  revision: 0,
  touch: () => {
    set((state) => ({ revision: state.revision + 1 }));
  },
  register: (read, ids) => {
    if (import.meta.env.DEV) {
      const taken = new Set(get().registrations.flatMap((r) => r.ids));
      for (const id of ids) {
        if (taken.has(id)) throw new Error(`Duplicate command id "${id}" (useCommand)`);
      }
    }
    nextToken += 1;
    const token = nextToken;
    set((state) => ({ registrations: [...state.registrations, { token, read, ids }] }));
    return () => {
      set((state) => ({ registrations: state.registrations.filter((r) => r.token !== token) }));
    };
  },
}));

/**
 * True inside the palette's own tree. A host rendered there (a module's search row) must not
 * register at all: a registration is read by the palette, and a page opened from it would unmount
 * the host and drop it. `useCommand` rejects it in development (a thrown error the palette's
 * boundary catches); in production it still skips the revision bump, which would loop (the bump
 * re-renders the palette, which re-renders the host, which bumps again).
 */
export const InPaletteContext = createContext(false);

/** The contextual commands registered right now. */
export function registeredCommands(): readonly Command[] {
  return useCommandStore.getState().registrations.flatMap((r) => r.read());
}

/**
 * Registers commands in the palette while the calling component is mounted (contextual
 * commands, SHL-FR-15). The registration follows the commands' ids; their `run`, `when`,
 * `children` and titles are read through a ref, so an inline array does not re-register.
 *
 * It publishes in layout effects, not passive ones: between a commit and its passive effects the
 * palette could otherwise run a stale closure, a command whose `when` just became false, or one
 * whose host has just unmounted.
 */
export function useCommand(command: Command | readonly Command[]): void {
  const commands: readonly Command[] = Array.isArray(command)
    ? (command as readonly Command[])
    : [command as Command];
  const latest = useRef(commands);
  const inPalette = useContext(InPaletteContext);
  if (inPalette && import.meta.env.DEV) {
    throw new Error('Components rendered by the palette must not register commands (useCommand).');
  }
  useLayoutEffect(() => {
    latest.current = commands;
    // The host rendered: whatever its commands show or do may have changed (`when`, titles,
    // children), so an open palette re-reads them. The palette compares what the rows show and
    // rebuilds its list only when that differs. The store is internal to the palette (it is not
    // exported from shell/sdk); hosts must not subscribe to it, or each render would re-render
    // them in a loop.
    if (!inPalette) useCommandStore.getState().touch();
  });
  const key = commands.map((c) => c.id).join('\n');
  useLayoutEffect(() => {
    assertUniqueCommandIds(latest.current, 'useCommand');
    return useCommandStore.getState().register(
      () => latest.current,
      latest.current.map((c) => c.id),
    );
  }, [key]);
}
