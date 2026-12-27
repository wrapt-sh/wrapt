import { Button, Icon, Input } from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { rowError } from '../errors';

export interface HostRow {
  id: number;
  host: string;
  environment: string;
}

let next = 1;
export const newRowId = (): number => next++;
export const hostRows = (hosts: readonly { host: string; environment?: string }[]): HostRow[] =>
  hosts.map((h) => ({ id: newRowId(), host: h.host, environment: h.environment ?? 'production' }));
export const blankHost = (): HostRow => ({ id: newRowId(), host: '', environment: 'production' });

/** The `hosts` field of a request: blank rows left out. */
export const hostsBody = (rows: readonly HostRow[]) =>
  rows
    .filter((r) => r.host.trim() !== '')
    .map((r) => ({ host: r.host.trim().toLowerCase(), environment: r.environment.trim() }));

/** Rows of host and environment (`HostEntry`), with add and remove; errors by `/hosts/<i>`. */
export function HostsEditor({
  rows,
  onChange,
  errors,
  prefix = '/hosts',
}: {
  rows: readonly HostRow[];
  onChange: (rows: HostRow[]) => void;
  errors: ReadonlyMap<string, string>;
  prefix?: string;
}) {
  const set = (id: number, patch: Partial<HostRow>): void => {
    onChange(rows.map((r) => (r.id === id ? { ...r, ...patch } : r)));
  };
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {rows.map((row, i) => {
        const error = rowError(errors, `${prefix}/${String(i)}`);
        return (
          <div key={row.id} className="flex min-w-0 flex-col gap-1">
            <div role="group" aria-label={`Host ${String(i + 1)}`} className="flex gap-2">
              <Input
                aria-label={`Host ${String(i + 1)} name`}
                aria-invalid={error !== undefined || undefined}
                className="min-w-0 flex-1 font-mono"
                placeholder="www.acme.example"
                value={row.host}
                onChange={(e) => {
                  set(row.id, { host: e.target.value });
                }}
              />
              <Input
                aria-label={`Host ${String(i + 1)} environment`}
                className="w-32 shrink-0"
                placeholder="production"
                value={row.environment}
                onChange={(e) => {
                  set(row.id, { environment: e.target.value });
                }}
              />
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove host ${row.host || String(i + 1)}`}
                onClick={() => {
                  onChange(rows.filter((r) => r.id !== row.id));
                }}
              >
                <Icon icon={X} size={14} />
              </Button>
            </div>
            {error ? <p className="text-xs text-bad-ink">{error}</p> : null}
          </div>
        );
      })}
      <div>
        <Button
          type="button"
          size="sm"
          onClick={() => {
            onChange([...rows, blankHost()]);
          }}
        >
          <Icon icon={Plus} size={14} />
          Add host
        </Button>
      </div>
    </div>
  );
}

export interface NetRow {
  id: number;
  cidr: string;
}
export const netRows = (nets: readonly string[]): NetRow[] =>
  nets.map((cidr) => ({ id: newRowId(), cidr }));

/** Rows of CIDR ranges; errors by `/internal_networks/<i>`. */
export function NetworksEditor({
  rows,
  onChange,
  errors,
}: {
  rows: readonly NetRow[];
  onChange: (rows: NetRow[]) => void;
  errors: ReadonlyMap<string, string>;
}) {
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {rows.map((row, i) => {
        const error = errors.get(`/internal_networks/${String(i)}`);
        return (
          <div key={row.id} className="flex min-w-0 flex-col gap-1">
            <div className="flex gap-2">
              <Input
                aria-label={`Network ${String(i + 1)}`}
                aria-invalid={error !== undefined || undefined}
                className="min-w-0 flex-1 font-mono"
                placeholder="203.0.113.0/24"
                value={row.cidr}
                onChange={(e) => {
                  onChange(rows.map((r) => (r.id === row.id ? { ...r, cidr: e.target.value } : r)));
                }}
              />
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove network ${row.cidr || String(i + 1)}`}
                onClick={() => {
                  onChange(rows.filter((r) => r.id !== row.id));
                }}
              >
                <Icon icon={X} size={14} />
              </Button>
            </div>
            {error ? <p className="text-xs text-bad-ink">{error}</p> : null}
          </div>
        );
      })}
      <div>
        <Button
          type="button"
          size="sm"
          onClick={() => {
            onChange([...rows, { id: newRowId(), cidr: '' }]);
          }}
        >
          <Icon icon={Plus} size={14} />
          Add network
        </Button>
      </div>
    </div>
  );
}

/** IANA zone names for the datalist of the time zone inputs. */
export function zoneNames(): string[] {
  try {
    return Intl.supportedValuesOf('timeZone');
  } catch {
    return ['UTC'];
  }
}

export function ZoneList({ id }: { id: string }) {
  return (
    <datalist id={id}>
      {zoneNames().map((z) => (
        <option key={z} value={z} />
      ))}
    </datalist>
  );
}
