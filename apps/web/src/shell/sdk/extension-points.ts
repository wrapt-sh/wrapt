import type { ReactNode } from 'react';
import type { SlotComponent } from './manifest';

/**
 * Extension points (ADR-0115 "Extension points", PL2). A plugin declares a named, versioned,
 * typed point and another plugin contributes to it. The contract types live here, in the SDK, so
 * both sides import them from `@/shell/sdk` and neither imports the other. Nothing contributes
 * yet: the registry is the host half of the mechanism and is tested in isolation.
 */

/** `single`: one contributor at most (a skin replaces the chrome). `multi`: every contribution counts. */
export type ExtensionSlot = 'single' | 'multi';

/** A declared point. `T` is what a contributor provides; it exists in the type only. */
export interface ExtensionPoint<T> {
  /** `<owner>.<name>`, for example `notes.skin`. */
  readonly id: string;
  /** The contract version; a contribution is accepted only for the version it was written for. */
  readonly version: string;
  readonly slot: ExtensionSlot;
  /** Phantom: carries `T` for inference, never set. */
  readonly contract?: T;
}

/** One contribution to a point. */
export interface Contribution<T> {
  /** The contributing plugin (`plugins.lock` id). */
  readonly pluginId: string;
  readonly impl: T;
}

/** Declares an extension point. A point is `multi` unless the options say `single`. */
export function defineExtensionPoint<T>(
  id: string,
  version: string,
  options: { slot?: ExtensionSlot } = {},
): ExtensionPoint<T> {
  return { id, version, slot: options.slot ?? 'multi' };
}

/** Thrown when a contribution breaks a rule; the message names the point and the plugin. */
export class ExtensionPointError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ExtensionPointError';
  }
}

export interface ExtensionRegistryDeps {
  /** The plugin ids in lock order; contributions resolve in this order. */
  order: readonly string[];
  /** Whether a plugin is enabled right now; read at every `resolve`, so a switch takes effect at once. */
  isEnabled: (pluginId: string) => boolean;
}

export interface ExtensionRegistry {
  /**
   * Adds a contribution. Throws when the plugin is not in the lock, when the point was already
   * contributed to under another version or slot kind, and, for a `single` point, when it already
   * has a contributor (the same plugin included).
   */
  contribute: <T>(point: ExtensionPoint<T>, pluginId: string, impl: T) => void;
  /**
   * The contributions of the plugins that are enabled now, in lock order (several of one plugin
   * keep the order they were added in). A `single` point yields at most one.
   */
  resolve: <T>(point: ExtensionPoint<T>) => readonly Contribution<T>[];
}

export function createExtensionRegistry(deps: ExtensionRegistryDeps): ExtensionRegistry {
  const points = new Map<string, ExtensionPoint<unknown>>();
  const contributions = new Map<string, Contribution<unknown>[]>();
  const rank = (pluginId: string): number => deps.order.indexOf(pluginId);

  return {
    contribute: (point, pluginId, impl) => {
      if (rank(pluginId) === -1) {
        throw new ExtensionPointError(
          `Plugin "${pluginId}" contributes to "${point.id}" but is not in the lock`,
        );
      }
      const known = points.get(point.id);
      if (known && (known.version !== point.version || known.slot !== point.slot)) {
        throw new ExtensionPointError(
          `Extension point "${point.id}" is declared as ${known.slot} v${known.version} and again as ${point.slot} v${point.version}`,
        );
      }
      const list = contributions.get(point.id) ?? [];
      const first = list[0];
      if (point.slot === 'single' && first) {
        throw new ExtensionPointError(
          `Extension point "${point.id}" takes one contributor and "${first.pluginId}" already provides it; "${pluginId}" is refused`,
        );
      }
      points.set(point.id, point);
      contributions.set(point.id, [...list, { pluginId, impl }]);
    },
    resolve: <T>(point: ExtensionPoint<T>) => {
      // Contributions were checked against the point's version and slot when they were made; a
      // caller that asks for another version of the same id must not get them cast to its type.
      const known = points.get(point.id);
      if (known && (known.version !== point.version || known.slot !== point.slot)) {
        throw new ExtensionPointError(
          `Extension point "${point.id}" has contributions for ${known.slot} v${known.version}; it was asked for as ${point.slot} v${point.version}`,
        );
      }
      const list = (contributions.get(point.id) ?? []) as Contribution<T>[];
      // Array.prototype.sort is stable: contributions of one plugin keep their order.
      return list
        .filter((c) => deps.isEnabled(c.pluginId))
        .sort((a, b) => rank(a.pluginId) - rank(b.pluginId));
    },
  };
}

/** Props of the two chrome slots of a `notes.skin`; the skin draws around `children`. */
export interface NotesSkinChromeProps {
  children: ReactNode;
}

/**
 * The `notes.skin` contract, version 1 (ADR-0115): a structural skin replaces the chrome of the
 * Notes list and of the editor (the Docs look). Token skins are content-tier and are not an
 * extension. Declared here only; Notes does not read it yet and no plugin contributes.
 */
export interface NotesSkin {
  /** What the person sees where they pick a look. */
  label: string;
  ListChrome: SlotComponent<NotesSkinChromeProps>;
  EditorChrome: SlotComponent<NotesSkinChromeProps>;
}

/** The `notes.skin` point: one skin at a time. */
export const notesSkinPoint = /* @__PURE__ */ defineExtensionPoint<NotesSkin>('notes.skin', '1', {
  slot: 'single',
});
