import type { ConnectorStyle } from './style.ts';

/** A named, built-in connector look. `style` carries every key, so applying it is complete. */
export interface ConnectorPreset {
  id: string;
  name: string;
  style: ConnectorStyle;
}

/** The six built-in presets of the connector Styles menu. */
export const CONNECTOR_PRESETS: readonly ConnectorPreset[] = [
  {
    id: 'default',
    name: 'Default',
    style: { stroke: 'muted', sw: 2, dash: 'solid', ah: 'none', bh: 'arrow', shape: 'elbow' },
  },
  {
    id: 'bold',
    name: 'Bold',
    style: { stroke: 'ink', sw: 4, dash: 'solid', ah: 'none', bh: 'triangle', shape: 'elbow' },
  },
  {
    id: 'dashed',
    name: 'Dashed',
    style: { stroke: 'muted', sw: 2, dash: 'dashed', ah: 'none', bh: 'arrow', shape: 'elbow' },
  },
  {
    id: 'dotted',
    name: 'Dotted',
    style: { stroke: 'muted', sw: 2, dash: 'dotted', ah: 'none', bh: 'none', shape: 'straight' },
  },
  {
    id: 'two-way',
    name: 'Two-way',
    style: { stroke: 'accent', sw: 2, dash: 'solid', ah: 'arrow', bh: 'arrow', shape: 'curved' },
  },
  {
    id: 'relation',
    name: 'Relation',
    style: { stroke: 'accent', sw: 2, dash: 'solid', ah: 'dot', bh: 'diamond', shape: 'straight' },
  },
];
