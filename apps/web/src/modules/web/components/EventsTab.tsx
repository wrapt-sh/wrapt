import { Button, Icon, Pill } from '@wrapt/ui';
import { Download, Flag, Plus, Radio } from 'lucide-react';
import { useState } from 'react';
import { downloadBlob, useModuleEnabled, usePluginEnabled } from '@/shell/sdk';
import { firesOn, goalMatches } from '../format';
import { csvName, fmtN, toCsv } from '../report';
import type { EventsTabEvent, EventsTabGoal, Goal, VirtualEvent } from '../types';
import { GoalDialog } from './GoalDialog';
import { LiveDrawer } from './LiveDrawer';
import { Panel, TD, TH } from './parts';
import { VirtualEventDialog } from './VirtualEventDialog';
import { WhereDataGoes } from './WhereDataGoes';

type Editing = { kind: 'event' | 'goal'; slug: string | undefined } | undefined;

/** What a row says it fires on: a virtual event's rules in words, else the description. */
const firesText = (e: EventsTabEvent): string =>
  e.match ? firesOn(e.match.event, e.match.rules) : e.description;

/**
 * The Events tab (DT5a A10, DT5b B3): the mockup's two-column grid. Left, the events seen in the
 * last 7 days merged with the virtual events (a virtual event's row opens its dialog); right, the
 * goals and "Where this data goes". The Live action opens the event stream drawer.
 */
export function EventsTab({
  property,
  rows,
  tabGoals,
  events,
  goals,
  writable,
  loading,
}: {
  property: string;
  /** The Events table (`GET .../events`). */
  rows: readonly EventsTabEvent[];
  /** The goals with their sessions and metric usages (same payload). */
  tabGoals: readonly EventsTabGoal[];
  /** The virtual events, for the dialogs. */
  events: readonly VirtualEvent[];
  /** The goals, for the dialogs. */
  goals: readonly Goal[];
  writable: boolean;
  /** The lists are still being read. */
  loading: boolean;
}) {
  const [editing, setEditing] = useState<Editing>();
  const [live, setLive] = useState(false);
  const crmModule = useModuleEnabled('crm');
  const crmPlugin = usePluginEnabled('crm');
  const revenuePlugin = usePluginEnabled('revenue');
  const modules = {
    product: useModuleEnabled('product'),
    revenue: useModuleEnabled('revenue') && revenuePlugin,
    crm: crmModule && crmPlugin,
  };
  const sessions = new Map(tabGoals.map((g) => [g.slug, g.sessions_7d]));
  const goalName = new Map(tabGoals.map((g) => [g.slug, g.name]));
  const download = (): void => {
    const csv = toCsv(
      ['Event', 'Kind', 'Fires on', 'Last 7 days'],
      rows.map((e) => [e.name, e.kind, firesText(e), e.count_7d > 0 ? String(e.count_7d) : '']),
      [],
    );
    downloadBlob(
      new Blob([csv], { type: 'text/csv;charset=utf-8' }),
      csvName('events', property, []),
    );
  };
  const close = (): void => {
    setEditing(undefined);
  };
  return (
    <div className="grid grid-cols-1 items-start gap-4 min-[900px]:grid-cols-[minmax(0,1.7fr)_minmax(0,1fr)]">
      <Panel
        title="Events"
        note="Defined in code or here. No tag manager."
        actions={
          <>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                setLive(true);
              }}
            >
              <Icon icon={Radio} size={14} />
              Live
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Download Events as CSV"
              title="Download Events as CSV"
              onClick={download}
            >
              <Icon icon={Download} size={14} />
            </Button>
            {writable ? (
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setEditing({ kind: 'event', slug: undefined });
                }}
              >
                <Icon icon={Plus} size={14} />
                New event
              </Button>
            ) : null}
          </>
        }
      >
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr>
                <th className={TH}>Event</th>
                <th className={TH}>Kind</th>
                <th className={TH}>Fires on</th>
                <th className={`${TH} text-right`}>Last 7 days</th>
              </tr>
            </thead>
            <tbody>
              {rows.length === 0 ? (
                <tr className="group/row">
                  <td colSpan={4} className={`${TD} text-center text-fg-3`}>
                    {loading ? 'Loading' : 'No events yet'}
                  </td>
                </tr>
              ) : (
                rows.map((e) => {
                  const virtual = e.kind === 'virtual';
                  const fires = firesText(e);
                  return (
                    <tr
                      key={e.name}
                      className={virtual ? 'group/row cursor-pointer hover:bg-hover' : 'group/row'}
                      onClick={
                        virtual
                          ? () => {
                              setEditing({ kind: 'event', slug: e.name });
                            }
                          : undefined
                      }
                    >
                      <td className={TD}>
                        {virtual ? (
                          <button
                            type="button"
                            title={e.title}
                            className="cursor-pointer font-mono text-[12px] hover:underline"
                            onClick={(event) => {
                              event.stopPropagation();
                              setEditing({ kind: 'event', slug: e.name });
                            }}
                          >
                            {e.name}
                          </button>
                        ) : (
                          <span className="font-mono text-[12px]">{e.name}</span>
                        )}
                      </td>
                      <td className={TD}>
                        <Pill variant={e.kind === 'auto' ? 'neutral' : 'draft'}>{e.kind}</Pill>
                      </td>
                      <td className={`${TD} text-fg-2`}>
                        {fires === '' ? '–' : fires}
                        {e.goals.map((slug) => (
                          <span
                            key={slug}
                            role="img"
                            aria-label={`Goal: ${goalName.get(slug) ?? slug}`}
                            title={`Goal: ${goalName.get(slug) ?? slug}`}
                            className="ml-1.5 inline-flex align-middle text-accent-ink"
                          >
                            <Icon icon={Flag} size={12} />
                          </span>
                        ))}
                      </td>
                      <td className={`${TD} text-right tabular-nums`}>
                        {e.count_7d > 0 || e.last_seen != null ? fmtN(e.count_7d) : '–'}
                      </td>
                    </tr>
                  );
                })
              )}
            </tbody>
          </table>
        </div>
      </Panel>
      <div className="flex min-w-0 flex-col gap-4">
        <Panel
          title="Goals"
          actions={
            writable ? (
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setEditing({ kind: 'goal', slug: undefined });
                }}
              >
                <Icon icon={Plus} size={14} />
                New goal
              </Button>
            ) : null
          }
        >
          {goals.length === 0 ? (
            <p className="py-2 text-fg-3">{loading ? 'Loading' : 'No goals yet'}</p>
          ) : (
            <ul className="flex flex-col">
              {goals.map((g) => (
                <li key={g.slug} className="border-t border-line first:border-t-0">
                  <button
                    type="button"
                    className="flex w-full min-w-0 cursor-pointer flex-col items-start gap-0.5 py-2 text-left hover:bg-hover"
                    onClick={() => {
                      setEditing({ kind: 'goal', slug: g.slug });
                    }}
                  >
                    <span className="flex w-full min-w-0 items-baseline gap-2">
                      <span className="min-w-0 flex-1 truncate">{g.name}</span>
                      {sessions.has(g.slug) ? (
                        <span className="shrink-0 text-xs text-fg-3 tabular-nums">
                          {fmtN(sessions.get(g.slug) ?? 0)} sessions
                        </span>
                      ) : null}
                    </span>
                    <span className="max-w-full truncate text-xs text-fg-3">
                      {goalMatches(g, events)}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </Panel>
        <WhereDataGoes goals={tabGoals} modules={modules} showAgents={rows.length > 0} />
      </div>
      <VirtualEventDialog
        open={editing?.kind === 'event'}
        property={property}
        slug={editing?.kind === 'event' ? editing.slug : undefined}
        events={events}
        goals={goals}
        writable={writable}
        onClose={close}
      />
      <GoalDialog
        open={editing?.kind === 'goal'}
        property={property}
        slug={editing?.kind === 'goal' ? editing.slug : undefined}
        goals={goals}
        virtualEvents={events}
        writable={writable}
        onClose={close}
      />
      {live ? (
        <LiveDrawer
          property={property}
          onClose={() => {
            setLive(false);
          }}
        />
      ) : null}
    </div>
  );
}
