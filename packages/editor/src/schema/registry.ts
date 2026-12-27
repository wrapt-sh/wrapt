import type { Schema } from '@tiptap/pm/model';
import registryJson from '../../schema/harness-doc.v1.json' with { type: 'json' };
import type { WraptPreset } from './presets.ts';

/** One attribute in the registry. `type` is `|`-joined tokens: string, number, boolean, null, array. */
export interface RegistryAttr {
  readonly type: string;
  /** Absent for a required attribute. */
  readonly default?: unknown;
  /** The only values allowed, when the attribute is an enumeration. */
  readonly values?: readonly unknown[];
}

export interface RegistryNode {
  readonly name: string;
  readonly group: string | null;
  readonly content: string;
  readonly inline: boolean;
  readonly atom: boolean;
  readonly marks: string | null;
  readonly attrs: Readonly<Record<string, RegistryAttr>>;
  readonly markdown: string;
  readonly presets: readonly WraptPreset[];
}

export interface RegistryMark {
  readonly name: string;
  /** Names of the marks this mark excludes (ProseMirror's resolved `excludes`). */
  readonly excludes: readonly string[];
  readonly attrs: Readonly<Record<string, RegistryAttr>>;
  readonly markdown: string;
  readonly presets: readonly WraptPreset[];
}

export interface Registry {
  readonly schema: string;
  readonly version: number;
  readonly nodes: readonly RegistryNode[];
  /** In mark-rank order. */
  readonly marks: readonly RegistryMark[];
}

/** The hand-curated registry `schema/harness-doc.v1.json` (the TypeScript half of ADR-0033 Decision 2). */
export const registry: Registry = registryJson as unknown as Registry;

type DumpedAttrs = Record<string, { default?: unknown }>;

export interface SchemaDump {
  nodes: {
    name: string;
    group: string | null;
    content: string;
    inline: boolean;
    atom: boolean;
    marks: string | null;
    attrs: DumpedAttrs;
  }[];
  marks: { name: string; excludes: string[]; attrs: DumpedAttrs }[];
}

function dumpAttrs(attrs: Record<string, { default?: unknown }> | undefined): DumpedAttrs {
  const out: DumpedAttrs = {};
  for (const [name, spec] of Object.entries(attrs ?? {})) {
    out[name] = 'default' in spec && spec.default !== undefined ? { default: spec.default } : {};
  }
  return out;
}

/** Dumps a ProseMirror schema in the registry's structure (without `type`, `markdown`, `presets`). */
export function dumpSchema(schema: Schema): SchemaDump {
  const nodes = Object.values(schema.nodes).map((type) => {
    const spec = type.spec;
    return {
      name: type.name,
      group: spec.group ?? null,
      content: spec.content ?? '',
      inline: type.isInline,
      atom: type.isAtom,
      marks: spec.marks ?? null,
      attrs: dumpAttrs(spec.attrs),
    };
  });
  const marks = Object.values(schema.marks).map((type) => ({
    name: type.name,
    excludes: Object.values(schema.marks)
      .filter((other) => type.excludes(other))
      .map((other) => other.name),
    attrs: dumpAttrs(type.spec.attrs),
  }));
  return { nodes, marks };
}
