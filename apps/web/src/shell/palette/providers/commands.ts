import type { Command, CommandContext } from '../../sdk/manifest';
import { assertUniqueCommandIds } from '../commands-store';
import { matchLocal } from '../match';
import type { CommandMatches } from '../model';
import { searchCommand } from '../global-commands';
import type { PaletteItem } from '../types';

/** A command with the label of the group it came from (a module's label, or "General"). */
export interface CommandEntry {
  command: Command;
  group: string;
}

export interface CommandSources {
  globals: readonly Command[];
  /** Per visible module, its `commands(ctx)` result. */
  manifest: readonly { label: string; commands: readonly Command[] }[];
  contextual: readonly Command[];
}

/** Whether a command is offered in this context; a throwing `when` hides the command. */
export function offered(command: Command, ctx: CommandContext): boolean {
  if (!command.when) return true;
  try {
    return command.when(ctx);
  } catch {
    return false;
  }
}

/** Every root command with its group label, before `when` is applied. */
export function listCommands(sources: CommandSources): CommandEntry[] {
  const all: CommandEntry[] = [
    ...sources.globals.map((command) => ({ command, group: command.group ?? 'General' })),
    ...sources.manifest.flatMap((m) =>
      m.commands.map((command) => ({ command, group: command.group ?? m.label })),
    ),
    ...sources.contextual.map((command) => ({ command, group: command.group ?? 'Commands' })),
  ];
  assertUniqueCommandIds(
    all.map((e) => e.command),
    'palette',
  );
  return all;
}

/**
 * All commands the palette may show right now: the shell's globals, each visible module's
 * `commands(ctx)` and those registered with `useCommand`, filtered by `when`. Ids must be unique
 * across all three (a duplicate throws in development).
 */
export function collectCommands(sources: CommandSources, ctx: CommandContext): CommandEntry[] {
  return listCommands(sources).filter((e) => offered(e.command, ctx));
}

/**
 * What the rows of these commands show and how they behave, as a string: equal signatures need
 * no rebuild of the list. A new `run` closure is not part of it (activation reads the live
 * command); whether the command is offered, and a title, a group or a destination, are.
 */
export function commandsSignature(
  commands: readonly Command[],
  ctx: CommandContext,
  group?: string,
): string {
  return JSON.stringify(
    commands.map((c) => [
      c.id,
      c.title,
      c.group ?? group,
      c.keywords,
      c.shortcut,
      c.placeholder,
      c.href,
      c.children !== undefined,
      c.run !== undefined,
      offered(c, ctx),
    ]),
  );
}

/** The row for a command. The id is prefixed so it never collides with an entity of the same name. */
export function commandItem(entry: CommandEntry, ranges: PaletteItem['highlights']): PaletteItem {
  const { command } = entry;
  return {
    id: `cmd:${command.id}`,
    kind: 'command',
    title: command.title,
    subtitle: entry.group,
    ...(ranges && ranges.length > 0 ? { highlights: ranges } : {}),
    ...(command.href ? { href: command.href } : {}),
    ...(command.shortcut ? { shortcut: command.shortcut } : {}),
    command,
  };
}

/**
 * The commands provider (local, synchronous). With a query, every command whose title or
 * keywords match by the local rule is listed; a strong match (a word of the title starts with
 * the query) goes first. After `>` an empty query lists them all. `Search for "…"` is always
 * offered for a non-empty query, as the last row of the palette.
 */
export function matchCommands(
  entries: readonly CommandEntry[],
  text: string,
  mode: 'all' | 'commands',
): CommandMatches {
  const query = text.trim();
  const strong: PaletteItem[] = [];
  const weak: PaletteItem[] = [];
  if (query === '') {
    if (mode === 'commands') strong.push(...entries.map((e) => commandItem(e, undefined)));
    return { strong, weak };
  }
  for (const entry of entries) {
    const match = matchLocal([entry.command.title, ...(entry.command.keywords ?? [])], query);
    if (!match) continue;
    (match.strong ? strong : weak).push(commandItem(entry, match.ranges));
  }
  const command = searchCommand(text);
  return {
    strong,
    weak,
    search: command ? commandItem({ command, group: 'General' }, undefined) : undefined,
  };
}

/** The rows of a sub-page: the page's commands filtered by the query. */
export function pageItems(
  commands: readonly Command[],
  group: string,
  text: string,
  ctx: CommandContext,
): PaletteItem[] {
  assertUniqueCommandIds(commands, 'sub-page');
  const items: PaletteItem[] = [];
  for (const command of commands) {
    if (!offered(command, ctx)) continue;
    const match = matchLocal([command.title, ...(command.keywords ?? [])], text);
    if (!match) continue;
    items.push(commandItem({ command, group: command.group ?? group }, match.ranges));
  }
  return items;
}
