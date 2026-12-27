import { Button } from '@wrapt/ui';
import type { Lead, LeadBasis, LeadBasisKind } from '../types';
import {
  activeBases,
  BASIS_LABEL,
  countedAs,
  howWeKnow,
  isActive,
  leadDate,
  personName,
  READ_ONLY_REASON,
} from './lead-parts';
import { TablePanel, TD, TH } from './ListParts';

/** One basis as a tag; a retracted one is struck through and carries its reason. */
function BasisTag({ basis }: { basis: LeadBasis }) {
  const retracted = !isActive(basis);
  return (
    <span
      className={`inline-block rounded-sm border border-line px-1.5 text-[11.5px] ${retracted ? 'line-through' : ''}`}
      title={retracted ? `Retracted: ${basis.retract_reason ?? ''}` : undefined}
    >
      {BASIS_LABEL[basis.basis]}
    </span>
  );
}

/**
 * The lead list (mockup `cpLeads` tables). `model` rows are people with a tracked touch in the
 * chosen model and can retract that touch; `also` rows are people linked by another basis (shown
 * beside the models, never counted in them) and can retract each such link. Names, never keys:
 * without `dc:crm.pii` the person reads "Person (hidden)".
 */
export function LeadTable({
  label,
  leads,
  mode,
  canRetract,
  emptyText,
  onRetract,
}: {
  label: string;
  leads: readonly Lead[];
  mode: 'model' | 'also';
  canRetract: boolean;
  emptyText: string;
  onRetract: (lead: Lead, basis: LeadBasisKind) => void;
}) {
  const columns = mode === 'model' ? 8 : 7;
  return (
    <TablePanel>
      <table aria-label={label} className="w-full border-collapse text-[12.5px]">
        <thead>
          <tr>
            <th className={TH}>Person</th>
            <th className={TH}>Company</th>
            <th className={TH}>{mode === 'model' ? 'Bases' : 'All bases'}</th>
            {mode === 'model' ? <th className={TH}>Counted as</th> : null}
            <th className={TH}>How we know</th>
            <th className={TH}>Date</th>
            <th className={TH}>
              <span className="sr-only">Actions</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {leads.length === 0 ? (
            <tr>
              <td colSpan={columns} className="px-2.5 py-6 text-center text-fg-3">
                {emptyText}
              </td>
            </tr>
          ) : (
            leads.map((lead) => {
              const retractable = (
                mode === 'model'
                  ? activeBases(lead).filter((b) => b.basis === 'touch')
                  : activeBases(lead).filter((b) => b.basis !== 'touch')
              ).slice(0, mode === 'model' ? 1 : undefined);
              const known = howWeKnow(lead);
              return (
                <tr key={lead.person_key} className="group/row">
                  <td className={TD}>{personName(lead)}</td>
                  <td className={TD}>{lead.company?.name ?? '–'}</td>
                  <td className={TD}>
                    <span className="flex flex-wrap gap-1">
                      {lead.bases.map((b, i) => (
                        <BasisTag key={`${b.basis}-${String(i)}`} basis={b} />
                      ))}
                    </span>
                  </td>
                  {mode === 'model' ? <td className={TD}>{countedAs(lead)}</td> : null}
                  <td className={`${TD} text-fg-2`}>
                    {known === '' ? <span className="text-fg-3">All links retracted</span> : known}
                  </td>
                  <td className={`${TD} text-fg-2`}>{leadDate(lead)}</td>
                  <td className={`${TD} text-right`}>
                    <span className="flex justify-end gap-1">
                      {retractable.map((b) => (
                        <Button
                          key={b.basis}
                          size="sm"
                          variant="ghost"
                          disabled={!canRetract}
                          title={canRetract ? undefined : READ_ONLY_REASON}
                          aria-label={`Retract the ${BASIS_LABEL[b.basis].toLowerCase()} link of ${personName(lead)}`}
                          onClick={() => {
                            onRetract(lead, b.basis);
                          }}
                        >
                          Retract
                        </Button>
                      ))}
                    </span>
                  </td>
                </tr>
              );
            })
          )}
        </tbody>
      </table>
    </TablePanel>
  );
}
