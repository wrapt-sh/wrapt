import type { ModuleManifest, Role } from './sdk/manifest';

/** Who is looking: the role and the feature flags that are on for them (ADR-0026 "Gating"). */
export interface Viewer {
  role: Role;
  features?: readonly string[] | ReadonlySet<string>;
}

function hasFeature(features: Viewer['features'], feature: string): boolean {
  if (!features) return false;
  return 'has' in features ? features.has(feature) : features.includes(feature);
}

/**
 * Whether a module is visible to the viewer: its `gate.roles` include the viewer's role and
 * its `gate.feature`, if any, is on. A module without a gate is visible to everyone. A hidden
 * module drops out of the module rail, the palette and the shortcut targets, and `/r/` treats
 * its prefixes as unknown. Later groups (navigation, palette, shortcuts) reuse this helper.
 */
export function isModuleVisible(manifest: ModuleManifest, viewer: Viewer): boolean {
  const gate = manifest.gate;
  if (!gate) return true;
  if (gate.roles && !gate.roles.includes(viewer.role)) return false;
  if (gate.feature !== undefined && !hasFeature(viewer.features, gate.feature)) return false;
  return true;
}

/**
 * The entity kinds (search group kinds) of the modules the viewer can see. A search asks for
 * these kinds only and drops any other hit it receives (ADR-0008 rule 4, PRD-00 section 11).
 */
export function visibleKinds(modules: readonly ModuleManifest[], viewer: Viewer): string[] {
  return modules
    .filter((m) => isModuleVisible(m, viewer))
    .flatMap((m) => (m.refs ?? []).map((r) => r.kind));
}
