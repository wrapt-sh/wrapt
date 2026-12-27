import type { ChannelRule, ChannelRules } from '@wrapt/api-client/platform';
import { Button, Icon, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { ArrowDown, ArrowUp, Pencil, Plus, X } from 'lucide-react';
import { useState } from 'react';
import { PersonName } from '@/shell/sdk';
import { TD, TH } from '../components/parts';
import { channelRulesQuery, channelVersionsQuery, saveChannelRules } from './api';
import { ChannelRuleDialog } from './ChannelRuleDialog';
import { FALLBACK, MAX_RULES, whenWords } from './channels';
import { AdminPanel, Problems, StaleNotice, useWrite } from './parts';

const when = (iso: string): string =>
  new Date(iso).toLocaleString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });

type Editing = { index: number } | 'new';

function RulesEditor({
  property,
  active,
  onStale,
}: {
  property: string;
  active: ChannelRules;
  onStale: () => void;
}) {
  // The set as it was when the editor opened: its version is the `If-Match` of the save.
  const [base] = useState(active);
  const [draft, setDraft] = useState<ChannelRule[]>(active.rules);
  const [editing, setEditing] = useState<Editing>();
  const save = useWrite(() => saveChannelRules(property, base.version, draft), undefined, onStale);
  const dirty = JSON.stringify(draft) !== JSON.stringify(base.rules);

  const move = (from: number, to: number): void => {
    const next = [...draft];
    const [item] = next.splice(from, 1);
    if (item) next.splice(to, 0, item);
    setDraft(next);
  };
  const edited = editing === undefined || editing === 'new' ? undefined : draft[editing.index];
  const taken = draft
    .filter((_, i) => editing === undefined || editing === 'new' || i !== editing.index)
    .map((r) => r.channel.toLowerCase());

  return (
    <>
      <ol aria-label="Channel rules" className="flex flex-col">
        {draft.map((rule, i) => (
          <li
            key={`${rule.channel}:${String(i)}`}
            className="flex items-start gap-2 border-t border-line py-2 first:border-t-0"
          >
            <span className="w-5 shrink-0 pt-px text-right font-mono text-[11px] text-fg-3">
              {i + 1}
            </span>
            <p className="min-w-0 flex-1 text-md">
              <span className="font-medium">{rule.channel}</span>
              <span className="text-fg-2"> — {whenWords(rule.when)}</span>
            </p>
            <span className="flex shrink-0 items-center">
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Move ${rule.channel} up`}
                disabled={i === 0}
                onClick={() => {
                  move(i, i - 1);
                }}
              >
                <Icon icon={ArrowUp} size={14} />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Move ${rule.channel} down`}
                disabled={i === draft.length - 1}
                onClick={() => {
                  move(i, i + 1);
                }}
              >
                <Icon icon={ArrowDown} size={14} />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Edit ${rule.channel}`}
                onClick={() => {
                  setEditing({ index: i });
                }}
              >
                <Icon icon={Pencil} size={14} />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove ${rule.channel}`}
                onClick={() => {
                  setDraft(draft.filter((_, x) => x !== i));
                }}
              >
                <Icon icon={X} size={14} />
              </Button>
            </span>
          </li>
        ))}
        <li className="flex items-start gap-2 border-t border-line py-2">
          <span className="w-5 shrink-0" />
          <p className="min-w-0 flex-1 text-md">
            <span className="font-medium">{FALLBACK}</span>
            <span className="text-fg-3"> — everything no rule above matches</span>
          </p>
        </li>
      </ol>
      <div className="flex flex-wrap items-center gap-2 pt-2">
        <Button
          type="button"
          size="sm"
          disabled={draft.length >= MAX_RULES}
          onClick={() => {
            setEditing('new');
          }}
        >
          <Icon icon={Plus} size={14} />
          Add rule
        </Button>
        <span className="flex-1" />
        <Problems problem={save.problem} />
        {save.problem && save.problem.fields.size > 0
          ? [...save.problem.fields].map(([p, text]) => (
              <p key={p} role="alert" className="text-sm text-bad-ink">
                {text}
              </p>
            ))
          : null}
        <Button
          type="button"
          variant="primary"
          size="sm"
          disabled={!dirty || save.busy}
          onClick={() => {
            save.run(undefined);
          }}
        >
          Save as new version
        </Button>
      </div>
      <ChannelRuleDialog
        key={editing === undefined ? 'closed' : editing === 'new' ? 'new' : String(editing.index)}
        open={editing !== undefined}
        rule={edited}
        taken={taken}
        onClose={() => {
          setEditing(undefined);
        }}
        onSave={(rule) => {
          if (editing === 'new') setDraft([...draft, rule]);
          else if (editing) setDraft(draft.map((r, i) => (i === editing.index ? rule : r)));
          setEditing(undefined);
        }}
      />
    </>
  );
}

function Versions({
  property,
  active,
  onStale,
}: {
  property: string;
  active: ChannelRules;
  onStale: () => void;
}) {
  const versions = useQuery(channelVersionsQuery(property));
  const restore = useWrite(
    (rules: ChannelRule[]) => saveChannelRules(property, active.version, rules),
    undefined,
    onStale,
  );
  const items = versions.data?.items ?? [];
  return (
    <div className="pt-4">
      <h3 className="pb-1 text-md font-medium">Versions</h3>
      <div className="overflow-x-auto">
        <table className="w-full border-collapse text-md">
          <caption className="sr-only">Rule set versions</caption>
          <thead>
            <tr>
              <th className={TH}>Version</th>
              <th className={TH}>Saved by</th>
              <th className={TH}>When</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {items.map((v) => (
              <tr key={v.version} className="group/row">
                <td className={TD}>
                  <span className="flex items-center gap-2">
                    {v.version}
                    {v.active ? <Pill variant="accent">Active</Pill> : null}
                  </span>
                </td>
                <td className={TD}>
                  {v.is_default || v.created_by == null ? (
                    'Default'
                  ) : (
                    <PersonName userId={v.created_by} />
                  )}
                </td>
                <td className={TD}>{v.created_at ? when(v.created_at) : '–'}</td>
                <td className={`${TD} text-right`}>
                  {v.active ? null : (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      disabled={restore.busy}
                      aria-label={`Restore version ${String(v.version)}`}
                      onClick={() => {
                        restore.run(v.rules);
                      }}
                    >
                      Restore
                    </Button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Problems problem={restore.problem} />
    </div>
  );
}

/** Admin > Web analytics > Channels (DT5a A12, D4): the active rule set in words, editable. */
export function ChannelsPanel({ property }: { property: string }) {
  const rules = useQuery(channelRulesQuery(property));
  const active = rules.data;
  const [stale, setStale] = useState(false);
  const onStale = (): void => {
    setStale(true);
  };
  return (
    <AdminPanel
      title="Channels"
      note={
        active ? `Version ${String(active.version)}${active.is_default ? ', default' : ''}` : ''
      }
    >
      {rules.isPending ? <p className="text-md text-fg-3">Loading channels…</p> : null}
      {rules.isError ? <p className="text-md text-fg-2">Could not load the channels.</p> : null}
      {active ? (
        <>
          {stale ? (
            <StaleNotice
              onReload={() => {
                setStale(false);
              }}
            />
          ) : null}
          <RulesEditor
            key={`${property}:${String(active.version)}`}
            property={property}
            active={active}
            onStale={onStale}
          />
          <Versions property={property} active={active} onStale={onStale} />
        </>
      ) : null}
    </AdminPanel>
  );
}
