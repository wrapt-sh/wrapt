import { Button, Input } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useState, type SyntheticEvent } from 'react';
import { methodologyQuery, recordMethodologyChange } from '../../api';
import { dayLabel } from '../../format';
import { Panel, Table, TD, TH } from '../Panel';
import { Faint, LoadError, Loading } from '../parts';
import { describeError, FIELD, InlineError, ReadOnlyNote, useRevenueAdmin } from './kit';

/** A variable's value as the dbt project reads it: lists joined, the rest as written. */
const valueText = (value: unknown): string =>
  Array.isArray(value)
    ? value.map(String).join(', ')
    : typeof value === 'string'
      ? value
      : JSON.stringify(value);

function RecordChange({ admin }: { admin: boolean }) {
  const [summary, setSummary] = useState('');
  const id = useId();
  const record = useMutation({
    mutationFn: (input: Parameters<typeof recordMethodologyChange>[0]) =>
      recordMethodologyChange(input),
  });
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    const text = summary.trim();
    if (text === '') return;
    record.mutate(
      { summary: text },
      {
        onSuccess: () => {
          setSummary('');
        },
      },
    );
  };
  return (
    <Panel title="Record a change" note="A note in the log; it raises revenue.methodology.changed">
      {admin ? null : (
        <ReadOnlyNote>Only revenue admins record changes to the methodology.</ReadOnlyNote>
      )}
      <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
        <div className={`${FIELD} min-w-[280px] flex-1`}>
          <label htmlFor={id}>Summary</label>
          <Input
            id={id}
            type="text"
            maxLength={500}
            disabled={!admin}
            value={summary}
            onChange={(event) => {
              setSummary(event.target.value);
            }}
          />
        </div>
        <Button
          type="submit"
          size="sm"
          disabled={!admin || summary.trim() === '' || record.isPending}
        >
          Record change
        </Button>
      </form>
      {record.isError ? (
        <InlineError className="mt-2">
          {describeError(record.error, 'The change could not be recorded.')}
        </InlineError>
      ) : null}
    </Panel>
  );
}

/**
 * Settings: Methodology (DT7c-b S4, PRD-09 REV-FR-09). What the build computes with (the dbt
 * variables), the tests that gate a publish and the log of recorded changes, newest first. Admins
 * add a note to the log.
 */
export function MethodologySettings() {
  const admin = useRevenueAdmin();
  const methodology = useQuery(methodologyQuery());
  const data = methodology.data;
  return (
    <div className="grid gap-4" data-revenue-settings="methodology">
      <Panel
        title="Variables"
        {...(data ? { note: `dbt variables · hash ${data.vars_hash.slice(0, 12)}` } : {})}
      >
        {!data ? (
          methodology.isError ? (
            <LoadError what="The methodology" />
          ) : (
            <Loading />
          )
        ) : (
          <Table>
            <thead>
              <tr>
                <th className={TH}>Name</th>
                <th className={TH}>Value</th>
              </tr>
            </thead>
            <tbody>
              {data.vars.map((variable) => (
                <tr key={variable.name} className="group/row">
                  <td className={TD}>{variable.name}</td>
                  <td className={TD}>{valueText(variable.value)}</td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
      </Panel>
      {data ? (
        <>
          <Panel title="Critical tests" note="A failing one blocks a publish">
            <ul className="grid gap-1">
              {data.critical_tests.map((name) => (
                <li key={name}>{name}</li>
              ))}
            </ul>
          </Panel>
          <Panel title="Change log">
            {data.changes.length === 0 ? (
              <p className="text-fg-3">No changes recorded yet.</p>
            ) : (
              <ul className="grid gap-2">
                {data.changes.map((change) => (
                  <li key={change.id}>
                    <div>{change.summary}</div>
                    <Faint>{dayLabel(change.created_at)}</Faint>
                  </li>
                ))}
              </ul>
            )}
          </Panel>
        </>
      ) : null}
      <RecordChange admin={admin} />
    </div>
  );
}
