import type { ReactNode } from 'react';
import type { ModuleManifest, SlotComponent, TaskExtrasSpec } from './manifest';

/**
 * Extension points: places in one plugin's screens where others add something of their own. The
 * plugin that has the place declares a named, versioned, typed point; another plugin names it in
 * its manifest (`contributes`). Neither imports the other's code, and both may be built and
 * released at different times: the shell matches them by the point's id and version.
 */

/** `single`: one contributor counts (a skin replaces the chrome). `multi`: every one does. */
export type ExtensionSlot = 'single' | 'multi';

/** A declared point. `T` is what a contributor provides; it exists in the type only. */
export interface ExtensionPoint<T> {
  /** `<owner>.<name>`, for example `notes.skin`. */
  readonly id: string;
  /**
   * The version of what `T` promises. Its owner changes it when an old contribution would no longer
   * work; the shell then leaves out the contributions for another version.
   */
  readonly version: string;
  readonly slot: ExtensionSlot;
  /** Phantom: carries `T` for inference, never set. */
  readonly contract?: T;
}

/** Declares an extension point. A point is `multi` unless the options say `single`. */
export function defineExtensionPoint<T>(
  id: string,
  version: string,
  options: { slot?: ExtensionSlot } = {},
): ExtensionPoint<T> {
  return { id, version, slot: options.slot ?? 'multi' };
}

/** What a module adds to a point of another (`ModuleManifest.contributes`); made by `contribute`. */
export interface ModuleContribution {
  readonly point: string;
  readonly version: string;
  /** Of a point for one, the app takes the first contribution and refuses the others. */
  readonly slot: ExtensionSlot;
  readonly impl: unknown;
}

/** One entry of a manifest's `contributes`, checked against the type of the point. */
export function contribute<T>(point: ExtensionPoint<T>, impl: T): ModuleContribution {
  return { point: point.id, version: point.version, slot: point.slot, impl };
}

/** One contribution to a point, as its owner reads it. */
export interface Contribution<T> {
  /** The module that contributed. */
  readonly module: string;
  readonly impl: T;
}

/** What the console says when a point for one gets a second contribution. */
export const refusalText = (point: string, holder: string, name: string): string =>
  `The extension point "${point}" takes one contributor and "${holder}" already provides it; what "${name}" adds to it is refused.`;

const said = new Set<string>();

type Contributor = Pick<ModuleManifest, 'id' | 'contributes' | 'taskExtras'>;

/**
 * What `modules` add to `point`, in their order. Contributions for another version of the point are
 * left out, so that a plugin that is older or newer than the point's owner takes nothing down.
 */
export function contributionsTo<T>(
  modules: readonly Contributor[],
  point: ExtensionPoint<T>,
): readonly Contribution<T>[] {
  const found = modules.flatMap((module) =>
    [
      ...(module.taskExtras ? [contribute(taskExtrasPoint, module.taskExtras)] : []),
      ...(module.contributes ?? []),
    ]
      .filter((c) => c.point === point.id && c.version === point.version)
      .map((c) => ({ module: module.id, impl: c.impl as T })),
  );
  if (point.slot === 'multi') return found;
  // The loader refuses a second one (`plugin-host/fit.ts`). This is for what it cannot see: two of
  // the app's own modules, or contributors that left out that the point is for one.
  const [first, ...others] = found;
  for (const { module } of others) {
    const text = refusalText(point.id, first?.module ?? '', module);
    if (!said.has(text)) console.error(text);
    said.add(text);
  }
  return first ? [first] : [];
}

/**
 * The sections and chips of a task, version 1. `ModuleManifest.taskExtras` is the short form of a
 * contribution to it.
 */
export const taskExtrasPoint = /* @__PURE__ */ defineExtensionPoint<TaskExtrasSpec>(
  'tasks.extras',
  '1',
);

/** Props of the two chrome slots of a `notes.skin`; the skin draws around `children`. */
export interface NotesSkinChromeProps {
  children: ReactNode;
}

/**
 * The `notes.skin` contract, version 1: a structural skin replaces the chrome of the Notes list and
 * of the editor (the Docs look). Declared here only; Notes does not read it yet and nobody
 * contributes.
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
