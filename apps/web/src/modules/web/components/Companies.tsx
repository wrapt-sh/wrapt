import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { usePluginEnabled } from '@/shell/sdk';
import { companiesQuery, type CompanyFilters } from '../api';
import { identifiedText, lastSeenText, pagesText } from '../format';
import type { WebProperty } from '../types';
import { CompanyDrawer } from './CompanyDrawer';
import { CrmCell, rowId, rowName, useAddToCrm } from './CompanyCells';
import { Choice, Panel, TD, TH } from './parts';

const ALL = 'all';
const IDENTIFIED = [
  { value: ALL, label: 'Everyone' },
  { value: 'identified', label: 'Signup' },
  { value: 'account', label: 'Product account' },
] as const;
const CRM = [
  { value: ALL, label: 'All companies' },
  { value: 'in', label: 'In the CRM' },
  { value: 'out', label: 'Not in the CRM' },
] as const;

/** The filters the report sends: the CRM filter only while the CRM plugin is enabled. */
export function withoutHiddenFilters(filters: CompanyFilters, crm: boolean): CompanyFilters {
  return crm || filters.crm === undefined ? filters : { ...filters, crm: undefined };
}

/**
 * The mockup's "Companies on the site" panel (`webCompaniesPanel`, DT5c D13): the last 7 days,
 * most people first. Intentional differences from the mockup: the caption, the Identified by
 * column, the two filter menus and no anonymous-company rows (PRD-06 section 6); a row opens the
 * company drawer (WEB-FR-41).
 */
export function Companies({
  property,
  filters,
  onFilters,
  selected,
  visitor,
  onSelect,
  onVisitor,
  canAdd,
}: {
  property: WebProperty;
  filters: CompanyFilters;
  onFilters: (next: CompanyFilters) => void;
  selected: string | undefined;
  visitor: string | undefined;
  onSelect: (company: string | undefined) => void;
  onVisitor: (person: string | undefined) => void;
  canAdd: boolean;
}) {
  // The CRM filter and column are the CRM's: hidden while that plugin is not enabled (PL7). A
  // saved URL's `crm` filter is ignored then, so no hidden control keeps rows out of the report.
  const crm = usePluginEnabled('crm');
  const query = useQuery(companiesQuery(property.slug, withoutHiddenFilters(filters, crm)));
  const add = useAddToCrm();
  const columns = crm ? 7 : 6;
  const data = query.data;
  const rows = data?.rows ?? [];
  const filtered = filters.identified !== undefined || filters.crm !== undefined;
  const filterMenus = (
    <>
      <Choice
        label="Identified by"
        value={filters.identified ?? ALL}
        options={IDENTIFIED}
        className="h-6.5 w-36"
        onChange={(v) => {
          onFilters({ ...filters, identified: v === ALL ? undefined : v });
        }}
      />
      {crm ? (
        <Choice
          label="CRM"
          value={filters.crm ?? ALL}
          options={CRM}
          className="h-6.5 w-36"
          onChange={(v) => {
            onFilters({ ...filters, crm: v === ALL ? undefined : v });
          }}
        />
      ) : null}
    </>
  );
  return (
    <>
      <Panel
        title="Companies on the site"
        note="Matched by signups and product accounts, last 7 days"
        actions={<span className="ml-2 flex items-center gap-1.5">{filterMenus}</span>}
      >
        {query.isError ? (
          <div role="alert" className="flex items-center gap-3 text-bad-ink">
            <span>The companies could not be loaded.</span>
            <Button
              size="sm"
              onClick={() => {
                void query.refetch();
              }}
            >
              Retry
            </Button>
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr>
                  <th className={TH}>Company</th>
                  <th className={`${TH} text-right`}>People</th>
                  <th className={`${TH} text-right`}>Pageviews</th>
                  <th className={TH}>Pages</th>
                  <th className={TH}>Last seen</th>
                  <th className={TH}>Identified by</th>
                  {crm ? <th className={TH}>CRM</th> : null}
                </tr>
              </thead>
              <tbody>
                {data === undefined ? (
                  <tr className="group/row">
                    <td colSpan={columns} className={`${TD} text-center text-fg-3`}>
                      <span role="status">Loading</span>
                    </td>
                  </tr>
                ) : rows.length === 0 ? (
                  <tr className="group/row">
                    <td colSpan={columns} className={`${TD} text-center text-fg-3`}>
                      {data.has_data || filtered
                        ? 'No companies match these filters'
                        : 'No companies yet'}
                    </td>
                  </tr>
                ) : (
                  rows.map((row) => (
                    <tr
                      key={rowId(row)}
                      className="group/row cursor-pointer hover:bg-hover"
                      onClick={() => {
                        onSelect(rowId(row));
                      }}
                    >
                      <td className={TD}>
                        <button
                          type="button"
                          className="inline-flex cursor-pointer items-center gap-[7px] text-left"
                        >
                          {row.buying_signal ? (
                            <span
                              title="Buying signal"
                              className="size-[7px] shrink-0 rounded-full bg-s2"
                            />
                          ) : (
                            <span
                              aria-hidden
                              className="size-[7px] shrink-0 rounded-full opacity-0"
                            />
                          )}
                          {rowName(row)}
                        </button>
                      </td>
                      <td className={`${TD} text-right tabular-nums`}>{row.people}</td>
                      <td className={`${TD} text-right tabular-nums`}>{row.pageviews}</td>
                      <td className={`${TD} font-mono text-[11.5px]`}>
                        {pagesText(row.top_pages)}
                      </td>
                      <td className={`${TD} text-fg-2`}>
                        {lastSeenText(row.last_seen, property.timezone)}
                      </td>
                      <td className={`${TD} text-fg-2`}>{identifiedText(row.identified_by)}</td>
                      {crm ? (
                        <td
                          className={TD}
                          onClick={(e) => {
                            e.stopPropagation();
                          }}
                        >
                          <CrmCell row={row} canAdd={canAdd} add={add} />
                        </td>
                      ) : null}
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        )}
        {rows.length > 0 ? (
          <p className="mt-2 text-[12px] text-fg-3">
            An orange dot marks a buying signal: pricing, security or docs pages read by more than
            one person.
          </p>
        ) : null}
      </Panel>
      {selected ? (
        <CompanyDrawer
          property={property}
          company={selected}
          visitor={visitor}
          canAdd={canAdd}
          add={add}
          onVisitor={onVisitor}
          onClose={() => {
            onSelect(undefined);
          }}
        />
      ) : null}
    </>
  );
}
