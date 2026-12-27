import { prosemirrorJSONToYXmlFragment, yXmlFragmentToProsemirrorJSON } from '@tiptap/y-tiptap';
import type * as Y from 'yjs';
import { getWraptSchema, validateDoc } from '../schema/index.ts';

/** The Y.Doc fragment holding the document (ADR-0032: field `default`). */
export const XML_FIELD = 'default';

/** A ProseMirror node in JSON form. */
export type DocJSON = Record<string, unknown>;

/**
 * Writes a `harness-doc` JSON document into the fragment `default` of `doc` (replacing what is
 * there) and returns `doc`. Throws, leaving `doc` untouched, if the JSON does not fit the Wrapt schema.
 */
export function jsonToYDoc(json: DocJSON, doc: Y.Doc): Y.Doc {
  // Validate the whole replacement first: a Yjs transaction does not roll back, so a throw after
  // the delete would leave the document empty.
  const checked = validateDoc(json);
  if (!checked.ok) throw new Error(`Invalid harness-doc: ${checked.error}`);
  getWraptSchema().nodeFromJSON(json).check();
  const fragment = doc.getXmlFragment(XML_FIELD);
  doc.transact(() => {
    fragment.delete(0, fragment.length);
    prosemirrorJSONToYXmlFragment(getWraptSchema(), json, fragment);
  });
  return doc;
}

/**
 * Reads the fragment `default` of `doc` as `harness-doc` JSON in ProseMirror's own form (every
 * attribute present with its default, like `Node.toJSON()`). Throws if the content does not fit
 * the Wrapt schema; the content guard is what detects that before an editor binds.
 */
export function yDocToJSON(doc: Y.Doc): DocJSON {
  const raw = yXmlFragmentToProsemirrorJSON(doc.getXmlFragment(XML_FIELD));
  return getWraptSchema().nodeFromJSON(raw).toJSON() as DocJSON;
}
