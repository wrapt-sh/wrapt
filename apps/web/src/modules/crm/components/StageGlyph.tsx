import { StatusGlyph } from '@wrapt/ui';
import type { StageKind } from '../types';

/** The mockup's chip glyph of a stage: the default stage keys map to a status glyph. */
const STAGES = {
  inbound: ['backlog', 'Inbound'],
  contacted: ['todo', 'Contacted'],
  demo: ['doing', 'Demo'],
  pilot: ['review', 'Pilot'],
  won: ['done', 'Won'],
  lost: ['canceled', 'Lost'],
} as const;

/**
 * The stage as a glyph. A custom stage takes the glyph of its kind; a missing stage (a company
 * without an open deal) is the Inbound glyph labelled "No open deal".
 */
export function StageGlyph({
  stage,
  kind,
  name,
  size = 12,
}: {
  stage: string | null | undefined;
  kind?: StageKind | undefined;
  /** The stage's own name, when the pipeline renamed it. */
  name?: string | undefined;
  size?: number;
}) {
  if (stage == null) return <StatusGlyph status="backlog" label="No open deal" size={size} />;
  if (Object.hasOwn(STAGES, stage)) {
    const [glyph, label] = STAGES[stage as keyof typeof STAGES];
    return <StatusGlyph status={glyph} label={name ?? label} size={size} />;
  }
  const glyph = kind === 'won' ? 'done' : kind === 'lost' ? 'canceled' : 'doing';
  return <StatusGlyph status={glyph} label={name ?? stage} size={size} />;
}
