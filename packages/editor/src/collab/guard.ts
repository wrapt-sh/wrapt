import { Plugin, PluginKey } from '@tiptap/pm/state';
import type { Schema } from '@tiptap/pm/model';
import { ySyncPluginKey, yUndoPluginKey } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

/**
 * y-tiptap names overlapping marks `name--hash` (eight characters of base64). Same pattern as
 * y-tiptap's own `yattr2markname`, which is not exported.
 */
const HASHED_MARK_NAME = /(.*)(--[a-zA-Z0-9+/=]{8})$/;

export const markNameOf = (attributeName: string): string =>
  HASHED_MARK_NAME.exec(attributeName)?.[1] ?? attributeName;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** Checks one `XmlText`: every mark name and every mark attribute must be in the schema. */
function scanText(text: Y.XmlText, schema: Schema): string | null {
  const deltas = text.toDelta() as { insert: unknown; attributes?: Record<string, unknown> }[];
  for (const delta of deltas) {
    for (const [attributeName, value] of Object.entries(delta.attributes ?? {})) {
      const name = markNameOf(attributeName);
      // Object.hasOwn: a name like "constructor" must not be found on the prototype.
      const type = Object.hasOwn(schema.marks, name) ? schema.marks[name] : undefined;
      if (type === undefined) return `unknown mark "${name}"`;
      if (!isRecord(value)) return `mark "${name}" has a value that is not an object`;
      for (const key of Object.keys(value)) {
        if (!Object.hasOwn(type.spec.attrs ?? {}, key)) {
          return `unknown attribute "${key}" on mark "${name}"`;
        }
      }
    }
  }
  return null;
}

/** Checks the name and the attribute keys of one `XmlElement` (not its children). */
function scanElementShallow(
  element: { readonly nodeName: string; getAttributes(): object },
  schema: Schema,
): string | null {
  const name = element.nodeName;
  const type = Object.hasOwn(schema.nodes, name) ? schema.nodes[name] : undefined;
  if (type === undefined || type.isText) return `unknown element "${name}"`;
  for (const key of Object.keys(element.getAttributes())) {
    if (!Object.hasOwn(type.spec.attrs ?? {}, key))
      return `unknown attribute "${key}" on "${name}"`;
  }
  return null;
}

/** Checks a Yjs type and everything below it; returns a description of the first problem, or null. */
function scanDeep(
  type: unknown,
  schema: Schema,
  isRoot = false,
  parentIsRoot = false,
): string | null {
  // y-tiptap projects only elements at the top level.
  if (parentIsRoot && !(type instanceof Y.XmlElement))
    return 'text or other content at the top level';
  if (type instanceof Y.XmlText) return scanText(type, schema);
  if (type instanceof Y.XmlElement) {
    const problem = scanElementShallow(type, schema);
    if (problem !== null) return problem;
  } else if (!(isRoot && type instanceof Y.XmlFragment)) {
    // Fragments below the root, hooks, maps and arrays are not part of the document model.
    return 'content that is not part of the document model';
  }
  for (const child of type.toArray()) {
    const problem = scanDeep(child, schema, false, isRoot);
    if (problem !== null) return problem;
  }
  return null;
}

/** Checks the whole fragment; returns a description of the first incompatibility, or null. */
export function scanFragment(fragment: Y.XmlFragment, schema: Schema): string | null {
  return scanDeep(fragment, schema, true);
}

export type ContentGuardListener = (state: { description: string }) => void;

/**
 * Watches a document fragment for content this client's schema does not know (D10) and, once it
 * finds some, keeps every local write away from the Y.Doc for the rest of the session.
 */
export type ContentGuard = {
  /** True from the first unknown element, attribute, mark or mark attribute on; never goes back. */
  readonly incompatible: boolean;
  /** What was found first, for the alert and the error report; null while compatible. */
  readonly description: string | null;
  /**
   * Calls `listener` once, when the content becomes incompatible. If it already is, the listener
   * is called before `subscribe` returns. Returns the unsubscribe function.
   */
  subscribe(listener: ContentGuardListener): () => void;
  /** The ProseMirror plugin (added by `collaborationExtensions`). */
  readonly plugin: Plugin;
  /** Stops observing the fragment and drops the listeners. */
  destroy(): void;
};

export const contentGuardKey = new PluginKey('wraptContentGuard');

const isChangeOrigin = (tr: { getMeta(key: unknown): unknown }): boolean => {
  const meta = tr.getMeta(ySyncPluginKey) as { isChangeOrigin?: boolean } | undefined;
  return meta?.isChangeOrigin === true;
};

/**
 * Creates a content guard for `fragment`. Create it, and so register its observer, **before** the
 * editor is constructed: Yjs calls observers in registration order, so the guard sees every change
 * before y-tiptap projects it and before the next user action can run.
 *
 * Once incompatible, synchronously:
 * 1. the plugin rejects every local document-changing transaction (typing, commands, UniqueID's
 *    ids), so y-tiptap never writes its projection, which has dropped what it does not know,
 *    back to the Y.Doc;
 * 2. the collaboration `UndoManager` loses its stacks and its tracked origins, because undo and
 *    redo write to Yjs directly, without a ProseMirror transaction the plugin could reject.
 */
export function createContentGuard(fragment: Y.XmlFragment, schema: Schema): ContentGuard {
  let description: string | null = null;
  const listeners = new Set<ContentGuardListener>();
  const undoManagers = new Set<Y.UndoManager>();
  let destroyed = false;

  const disarm = (): void => {
    for (const manager of undoManagers) {
      manager.clear();
      manager.trackedOrigins.clear();
    }
  };

  const markIncompatible = (problem: string): void => {
    if (description !== null) return;
    description = problem;
    disarm();
    for (const listener of [...listeners]) listener({ description: problem });
  };

  const observer = (events: Y.YEvent<Y.AbstractType<unknown>>[]): void => {
    if (description !== null) return;
    for (const event of events) {
      const target = event.target;
      let problem: string | null = null;
      if (target instanceof Y.XmlText) {
        problem = scanText(target, schema);
      } else {
        if (target instanceof Y.XmlElement) {
          if (event.changes.keys.size > 0) problem = scanElementShallow(target, schema);
        }
        // Whatever was inserted below the target is scanned whole.
        for (const item of event.changes.added) {
          if (problem !== null) break;
          problem =
            item.content instanceof Y.ContentType
              ? scanDeep(item.content.type, schema, false, target === fragment)
              : 'content that is not part of the document model';
        }
      }
      if (problem !== null) {
        markIncompatible(problem);
        return;
      }
    }
  };

  const plugin = new Plugin({
    key: contentGuardKey,
    filterTransaction: (tr) => description === null || !tr.docChanged || isChangeOrigin(tr),
    props: { editable: () => description === null },
    view: (view) => {
      const manager = (
        yUndoPluginKey.getState(view.state) as { undoManager?: Y.UndoManager } | undefined
      )?.undoManager;
      if (manager !== undefined) {
        undoManagers.add(manager);
        if (description !== null) disarm();
      }
      return {
        destroy: () => {
          if (manager !== undefined) undoManagers.delete(manager);
        },
      };
    },
  });

  // The whole fragment once, then only what changes.
  const initial = scanFragment(fragment, schema);
  if (initial !== null) description = initial;
  fragment.observeDeep(observer);

  return {
    get incompatible() {
      return description !== null;
    },
    get description() {
      return description;
    },
    subscribe(listener) {
      if (description !== null) {
        listener({ description });
        return () => undefined;
      }
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    plugin,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      fragment.unobserveDeep(observer);
      listeners.clear();
      undoManagers.clear();
    },
  };
}
