/** `@wrapt/editor/schema`: the ProseMirror schema `harness-doc` v1 as a TipTap 3 extension set. */
export {
  getWraptSchema,
  WRAPT_DOC_SCHEMA,
  WRAPT_DOC_VERSION,
  wraptExtensions,
  type WraptExtensionOptions,
} from './extensions.ts';
export { isAllowedHref, isUuid, UUID_PATTERN } from './href.ts';
export { BLOCK_ID_TYPES, BlockId, generateID } from './ids.ts';
export { WraptLink } from './link.ts';
export { CALLOUT_VARIANTS, type CalloutVariant } from './nodes.ts';
export {
  PRESET_HEADING_LEVELS,
  PRESET_NAMES,
  PRESETS,
  type WraptPreset,
  type PresetSpec,
} from './presets.ts';
export {
  dumpSchema,
  registry,
  type Registry,
  type RegistryAttr,
  type RegistryMark,
  type RegistryNode,
  type SchemaDump,
} from './registry.ts';
export { validateDoc, type ValidationResult } from './validate.ts';
