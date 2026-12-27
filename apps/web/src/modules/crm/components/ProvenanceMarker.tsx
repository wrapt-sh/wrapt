import { Icon, Tooltip, TooltipContent, TooltipTrigger } from '@wrapt/ui';
import { Bot, Download, Globe, RefreshCw, Settings, User } from 'lucide-react';
import { PersonName, useEntity } from '@/shell/sdk';
import { fmtDate } from '../format';
import type { FieldValue, Provenance } from '../types';
import { titleOf } from './NamedChip';

type Source = NonNullable<FieldValue['source']>;

const ICONS = { user: User, loop: RefreshCw, import: Download, vendor: Globe, system: Settings };

/** The loop a value came from: `L-1/run-14` and `L-1` both give `L-1`. */
export function loopOf(source: Pick<Provenance, 'source_ref'>): string | undefined {
  return source.source_ref?.split('/')[0];
}

function LoopName({ refId }: { refId: string }) {
  const entity = useEntity(refId);
  return <>{titleOf(entity.data) ?? refId}</>;
}

/** Who and when, in words: "Edited by Tom Becker, Oct 17" (CRM-FR-11). */
function Words({ source }: { source: Source }) {
  const at = fmtDate(source.applied_at);
  const loop = loopOf(source);
  const confidence =
    typeof source.confidence === 'number'
      ? `, ${String(Math.round(source.confidence * 100))}% sure`
      : '';
  switch (source.kind) {
    case 'loop':
      return (
        <>
          Filled in by {loop ? <LoopName refId={loop} /> : 'a loop'}
          {confidence}, {at}
        </>
      );
    case 'import':
      return <>Imported, {at}</>;
    case 'vendor':
      return <>From a data vendor, {at}</>;
    case 'system':
      return <>Set by the system, {at}</>;
    case 'user':
      return (
        <>
          Edited by{' '}
          <PersonName userId={source.applied_by.user_id} actorKind={source.applied_by.type} />, {at}
        </>
      );
  }
}

/**
 * The marker beside a field that a person, an agent, a loop or an import wrote, with a hover card
 * that names the source and the day (CRM-FR-11). It stays quiet: a 12 px faint glyph.
 */
export function ProvenanceMarker({
  field,
  label,
}: {
  field: FieldValue | undefined;
  /** The field's name, for the button's accessible name. */
  label?: string;
}) {
  const source = field?.source;
  if (!source) return null;
  const glyph =
    source.applied_by.type === 'agent' && source.kind === 'user' ? Bot : ICONS[source.kind];
  return (
    <Tooltip>
      <TooltipTrigger
        type="button"
        aria-label={`Source of ${label ?? 'this field'}`}
        data-source={source.kind}
        className="inline-grid size-4.5 shrink-0 place-items-center rounded-sm text-fg-3 outline-offset-1 hover:text-fg-2 focus-visible:outline-2 focus-visible:outline-accent"
      >
        <Icon icon={glyph} size={12} />
      </TooltipTrigger>
      <TooltipContent>
        <Words source={source} />
      </TooltipContent>
    </Tooltip>
  );
}
