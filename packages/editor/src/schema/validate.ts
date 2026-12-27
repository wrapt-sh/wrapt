import { getWraptSchema } from './extensions.ts';
import { isUuid } from './href.ts';
import { registry, type RegistryAttr } from './registry.ts';

export type ValidationResult = { ok: true } | { ok: false; error: string };

const fail = (error: string): ValidationResult => ({ ok: false, error });

function kindOf(value: unknown): string {
  if (value === null) return 'null';
  if (Array.isArray(value)) return 'array';
  return typeof value;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Checks the attributes of one node or mark against the registry; returns an error or null. */
function checkAttrs(
  where: string,
  attrs: unknown,
  spec: Readonly<Record<string, RegistryAttr>>,
): string | null {
  if (attrs !== undefined && !isRecord(attrs)) return `${where}: attrs must be an object`;
  const given = attrs ?? {};
  for (const key of Object.keys(given)) {
    if (!(key in spec)) return `${where}: unknown attribute "${key}"`;
  }
  for (const [name, def] of Object.entries(spec)) {
    const present = name in given && given[name] !== undefined;
    if (!present) {
      if (!('default' in def)) return `${where}: missing required attribute "${name}"`;
      continue;
    }
    const value = given[name];
    if (!def.type.split('|').includes(kindOf(value))) {
      return `${where}: attribute "${name}" must be ${def.type}, got ${JSON.stringify(value)}`;
    }
    if (def.values !== undefined && !def.values.includes(value)) {
      return `${where}: attribute "${name}" must be one of ${def.values.map((v) => JSON.stringify(v)).join(', ')}, got ${JSON.stringify(value)}`;
    }
    if (name === 'file_id' && !isUuid(value)) {
      return `${where}: attribute "file_id" must be a UUID, got ${JSON.stringify(value)}`;
    }
  }
  return null;
}

const NODES = new Map(registry.nodes.map((n) => [n.name, n]));
const MARKS = new Map(registry.marks.map((m) => [m.name, m]));

function checkNode(json: unknown, path: string): string | null {
  if (!isRecord(json)) return `${path}: a node must be an object`;
  const type = json['type'];
  if (typeof type !== 'string') return `${path}: a node needs a string "type"`;
  const entry = NODES.get(type);
  if (entry === undefined) return `${path}: unknown node type "${type}"`;
  const where = `${path} (${type})`;
  const attrError = checkAttrs(where, json['attrs'], entry.attrs);
  if (attrError !== null) return attrError;

  const marks = json['marks'];
  if (marks !== undefined) {
    if (!Array.isArray(marks)) return `${where}: marks must be an array`;
    for (const mark of marks as unknown[]) {
      if (!isRecord(mark) || typeof mark['type'] !== 'string')
        return `${where}: a mark needs a "type"`;
      const markEntry = MARKS.get(mark['type']);
      if (markEntry === undefined) return `${where}: unknown mark "${mark['type']}"`;
      const markError = checkAttrs(
        `${where} mark "${mark['type']}"`,
        mark['attrs'],
        markEntry.attrs,
      );
      if (markError !== null) return markError;
    }
  }

  const content = json['content'];
  if (content !== undefined) {
    if (!Array.isArray(content)) return `${where}: content must be an array`;
    for (const [i, child] of (content as unknown[]).entries()) {
      const error = checkNode(child, `${path}/${type}[${String(i)}]`);
      if (error !== null) return error;
    }
  }
  return null;
}

/**
 * Validates a document in ProseMirror JSON against `harness-doc` v1: the root is a `doc`; every
 * node, mark and attribute is known and of its registered type; `file_id` is a UUID; and every
 * node sits where the content expressions allow it. Unknown content is rejected, never dropped.
 */
export function validateDoc(json: unknown): ValidationResult {
  if (!isRecord(json)) return fail('a document must be an object');
  if (json['type'] !== 'doc') return fail('the root node must have type "doc"');
  const shapeError = checkNode(json, 'doc');
  if (shapeError !== null) return fail(shapeError);
  try {
    getWraptSchema().nodeFromJSON(json).check();
  } catch (error) {
    return fail(error instanceof Error ? error.message : String(error));
  }
  return { ok: true };
}
