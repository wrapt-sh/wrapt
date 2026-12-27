import { TimeSeriesChart } from '@wrapt/charts';
import { Drawer, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { usePluginEnabled } from '@/shell/sdk';
import { companyQuery } from '../api';
import { identifiedText, lastSeenText } from '../format';
import { fmtN } from '../report';
import type { CompanyDetail, WebProperty } from '../types';
import { CrmChip } from './CompanyChip';
import { CrmCell, FailedRead, NO_PII, rowName, type useAddToCrm } from './CompanyCells';
import { Tile } from './OverviewReport';
import { Panel, TD, TH } from './parts';
import { VisitorView } from './VisitorView';

/**
 * The company drawer (WEB-FR-41, `?company=`): name, CRM chip and stage, who identified it, the
 * tiles, the top pages, the people and pageviews per day, and the people. With `dc:analytics.pii`
 * a person opens the visitor view in this same drawer (`?visitor=`); without it a line says who
 * can see people.
 */
export function CompanyDrawer({
  property,
  company,
  visitor,
  canAdd,
  add,
  onVisitor,
  onClose,
}: {
  property: WebProperty;
  company: string;
  visitor: string | undefined;
  canAdd: boolean;
  add: ReturnType<typeof useAddToCrm>;
  onVisitor: (person: string | undefined) => void;
  onClose: () => void;
}) {
  const query = useQuery(companyQuery(property.slug, company));
  const detail = query.data;
  const name = detail ? rowName(detail.row) : 'Company';
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      {visitor ? (
        <VisitorView
          property={property}
          person={visitor}
          companyName={detail ? name : undefined}
          onBack={() => {
            onVisitor(undefined);
          }}
        />
      ) : (
        <DrawerContent aria-label={name}>
          <DrawerHeader>
            <DrawerTitle>{name}</DrawerTitle>
          </DrawerHeader>
          <DrawerBody>
            {query.isError ? (
              <FailedRead error={query.error} what="company" onRetry={() => void query.refetch()} />
            ) : detail === undefined ? (
              <p role="status" className="text-fg-3">
                Loading
              </p>
            ) : (
              <Detail
                detail={detail}
                property={property}
                canAdd={canAdd}
                add={add}
                onVisitor={onVisitor}
              />
            )}
          </DrawerBody>
        </DrawerContent>
      )}
    </Drawer>
  );
}

function Detail({
  detail,
  property,
  canAdd,
  add,
  onVisitor,
}: {
  detail: CompanyDetail;
  property: WebProperty;
  canAdd: boolean;
  add: ReturnType<typeof useAddToCrm>;
  onVisitor: (person: string | undefined) => void;
}) {
  const { row } = detail;
  // The people's CRM column is the CRM's: hidden while that plugin is not enabled (PL7).
  const crm = usePluginEnabled('crm');
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <CrmCell row={row} canAdd={canAdd} add={add} />
        <span className="text-fg-2">Identified by {identifiedText(row.identified_by)}</span>
        {row.buying_signal ? (
          <span className="inline-flex items-center gap-1.5 text-fg-2">
            <span aria-hidden className="size-[7px] rounded-full bg-s2" />
            Buying signal
          </span>
        ) : null}
      </div>
      <div className="grid grid-cols-2 rounded-lg border border-line bg-surface shadow-sm @min-[480px]:grid-cols-4">
        <Tile label="People" value={fmtN(row.people)} />
        <Tile label="Pageviews" value={fmtN(row.pageviews)} />
        <Tile label="Sessions" value={fmtN(row.sessions)} />
        <Tile
          label="Last seen"
          value={
            <span className="text-[15px]">{lastSeenText(row.last_seen, property.timezone)}</span>
          }
        />
      </div>
      <Panel title="Top pages">
        {row.top_pages.length === 0 ? (
          <p className="text-fg-3">No pages yet</p>
        ) : (
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Page</th>
                <th className={`${TH} text-right`}>Pageviews</th>
              </tr>
            </thead>
            <tbody>
              {row.top_pages.map((p) => (
                <tr key={p.path} className="group/row">
                  <td className={`${TD} font-mono text-[11.5px]`}>{p.path}</td>
                  <td className={`${TD} text-right tabular-nums`}>{p.views}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Panel>
      <Panel title="Pageviews per day">
        <TimeSeriesChart
          title="Pageviews per day"
          hideTitle
          height={160}
          series={[
            {
              id: 'pageviews',
              label: 'Pageviews',
              slot: 1,
              data: detail.series.map((d) => ({ x: d.day, y: d.pageviews })),
            },
          ]}
          extras={[{ label: 'People', values: detail.series.map((d) => d.people) }]}
        />
      </Panel>
      <Panel title="People">
        {detail.people_hidden ? (
          <div className="grid gap-1">
            <p className="text-fg-2">{fmtN(row.people)} people</p>
            <p className="text-fg-3">{NO_PII}</p>
          </div>
        ) : detail.people.length === 0 ? (
          <p className="text-fg-3">No people yet</p>
        ) : (
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Person</th>
                <th className={`${TH} text-right`}>Sessions</th>
                <th className={TH}>Last seen</th>
                {crm ? <th className={TH}>CRM</th> : null}
              </tr>
            </thead>
            <tbody>
              {detail.people.map((p) => {
                const label = p.name ?? p.email ?? 'Unknown person';
                return (
                  <tr key={p.person_id} className="group/row">
                    <td className={TD}>
                      <button
                        type="button"
                        className="cursor-pointer text-left text-accent-ink hover:underline"
                        onClick={() => {
                          onVisitor(p.person_id);
                        }}
                      >
                        {label}
                      </button>
                    </td>
                    <td className={`${TD} text-right tabular-nums`}>{p.sessions ?? '–'}</td>
                    <td className={`${TD} text-fg-2`}>
                      {p.last_seen ? lastSeenText(p.last_seen, property.timezone) : '–'}
                    </td>
                    {crm ? (
                      <td className={TD}>
                        {p.crm_person_key ? <CrmChip refId={p.crm_person_key} /> : null}
                      </td>
                    ) : null}
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </Panel>
    </>
  );
}
