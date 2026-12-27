import { cn } from '@wrapt/ui';
import { formatDay } from '../model';
import { costText, expiryState, gaveSummary, gotSummary } from '../partners-model';
import { PARTNER_STAGE_LABEL, type Partner } from '../types';
import { TablePanel, TD, TH } from './ListParts';
import { todayIso } from './partner-failure';

const EXPIRY_TEXT = { none: '', ok: '', soon: ' · expires soon', expired: ' · expired' } as const;

function visitsText(partner: Partner): string {
  const visits = partner.traffic?.visits ?? null;
  return visits === null ? '–' : visits.toLocaleString('en-US');
}

/** The table by partner (CMP-FR-33): name, outlet, stage, gave, got, cost, visits, leads, expiry. */
export function PartnersTable({
  partners,
  selectedId,
  onSelect,
}: {
  partners: readonly Partner[];
  selectedId: string | undefined;
  onSelect: (id: string) => void;
}) {
  const today = todayIso();
  return (
    <TablePanel>
      <table aria-label="Partners table" className="w-full border-collapse text-[12.5px]">
        <thead>
          <tr>
            <th className={TH}>Partner</th>
            <th className={TH}>Outlet</th>
            <th className={TH}>Stage</th>
            <th className={TH}>Gave</th>
            <th className={TH}>Got</th>
            <th className={`${TH} text-right`}>Cost</th>
            <th className={`${TH} text-right`}>Visits</th>
            <th className={`${TH} text-right`}>Leads</th>
            <th className={TH}>Access expires</th>
          </tr>
        </thead>
        <tbody>
          {partners.map((p) => {
            const expires = p.access?.expires_at ?? null;
            return (
              <tr
                key={p.id}
                aria-selected={p.id === selectedId}
                className={cn('group/row', p.id === selectedId && 'bg-accent-soft')}
              >
                <td className={TD}>
                  <button
                    type="button"
                    className="font-medium hover:underline focus-visible:outline-2 focus-visible:outline-accent"
                    onClick={() => {
                      onSelect(p.id);
                    }}
                  >
                    {p.person.name}
                  </button>
                </td>
                <td className={`${TD} text-fg-2`}>{p.outlet}</td>
                <td className={TD}>{PARTNER_STAGE_LABEL[p.stage]}</td>
                <td className={`${TD} text-fg-2`}>{gaveSummary(p)}</td>
                <td className={`${TD} text-fg-2`}>{gotSummary(p)}</td>
                <td className={`${TD} text-right font-mono`}>{costText(p.cost)}</td>
                <td className={`${TD} text-right font-mono`}>{visitsText(p)}</td>
                <td className={`${TD} text-right font-mono`}>{p.leads}</td>
                <td className={TD}>
                  {expires === null ? (
                    '–'
                  ) : (
                    <>
                      {formatDay(expires)}
                      <span className="text-warn-ink">{EXPIRY_TEXT[expiryState(p, today)]}</span>
                    </>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </TablePanel>
  );
}
