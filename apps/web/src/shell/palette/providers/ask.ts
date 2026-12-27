import type { PaletteItem } from '../types';

/**
 * The Ask provider (plan home-launchpad E14, HL7; ADR-0026 as amended; PRD-00 SHL-FR-16; mockup
 * `lp-ask-open` row): "Ask: <query>" for a non-empty query where Ask is offered. The palette puts
 * it last, after "Search for …"; opening it closes the palette and opens the Ask overlay with the
 * query. Not offered after `>` (commands) or on a sub-page: the palette does not ask for it there.
 */
export function askRow(text: string, available: boolean): PaletteItem | undefined {
  const question = text.trim();
  if (!available || question === '') return undefined;
  return {
    id: 'ask',
    kind: 'ask',
    title: `Ask: ${question}`,
    subtitle: 'An answer with sources, from what you can open',
    shortcut: 'mod+j',
    question,
  };
}
