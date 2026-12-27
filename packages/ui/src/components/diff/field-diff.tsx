import type { ReactNode } from 'react';
import { cn } from '../../lib/cn';
import { ChangeMark } from './change-mark';

export interface FieldDiffRow {
  field: string;
  label: string;
  value_type: 'text' | 'number' | 'enum' | 'people' | 'refs' | 'list' | 'date' | 'money';
  before: unknown;
  after: unknown;
  source?: {
    label: string;
    url?: string | null;
    ref?: string | null;
    quote?: string | null;
  } | null;
  confidence?: number | null;
  edited?: boolean | null;
  proposed?: unknown;
}

export interface FieldDiffProps {
  rows: FieldDiffRow[];
  renderValue?: (value: unknown, valueType: string) => ReactNode | undefined;
  renderRef?: (ref: string) => ReactNode;
  renderPerson?: (userId: string) => ReactNode;
  caption?: string;
  className?: string;
}

const numberFormat = new Intl.NumberFormat('en-US');
// Date-only values describe a calendar day, independent of the reader's timezone.
const dateFormat = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeZone: 'UTC' });
const dateTimeFormat = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium' });
const empty = (value: unknown): boolean =>
  value === null ||
  value === undefined ||
  value === '' ||
  (Array.isArray(value) && value.length === 0);

function jsonText(value: unknown): string {
  try {
    if (typeof value === 'function' || typeof value === 'symbol') return String(value);
    return JSON.stringify(value);
  } catch {
    // DiffDoc is JSON, but a host callback can still pass an unserialisable value.
    return String(value);
  }
}

function isList(value: unknown): value is (string | number)[] {
  return (
    Array.isArray(value) &&
    value.every(
      (item: unknown) =>
        typeof item === 'string' || (typeof item === 'number' && Number.isFinite(item)),
    )
  );
}

function isIds(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item: unknown) => typeof item === 'string');
}

function Source({
  source,
  renderRef,
}: { source: FieldDiffRow['source'] } & Pick<FieldDiffProps, 'renderRef'>) {
  if (!source) return <span className="text-fg-3">—</span>;
  let url: URL | undefined;
  try {
    const parsed = new URL(source.url ?? '');
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') url = parsed;
  } catch {
    // Malformed and relative URLs stay visible as plain text.
  }
  return (
    <div className="space-y-1 text-sm text-fg-2">
      {url ? (
        <div>
          <a
            href={url.href}
            target="_blank"
            rel="noopener noreferrer nofollow"
            title={url.href}
            className="text-accent-ink underline underline-offset-2"
          >
            {source.label}
          </a>
          {' · '}
          {url.host}
        </div>
      ) : (
        <div>
          {source.label}
          {source.url ? <> · {source.url}</> : null}
        </div>
      )}
      {source.ref ? <div>{renderRef ? renderRef(source.ref) : source.ref}</div> : null}
      {source.quote ? (
        <blockquote className="border-l-2 border-line-2 pl-2 whitespace-pre-wrap">
          {source.quote}
        </blockquote>
      ) : null}
    </div>
  );
}

/** A read-only DiffDoc field table. Entity and people rendering belongs to the host. */
export function FieldDiff({
  rows,
  renderValue,
  renderRef,
  renderPerson,
  caption = 'Proposed field changes',
  className,
}: FieldDiffProps) {
  function defaultValue(value: unknown, valueType: string): ReactNode {
    if (empty(value)) return <span className="text-fg-3">Empty</span>;
    if ((valueType === 'text' || valueType === 'enum') && typeof value === 'string')
      return <span>{value}</span>;
    if (valueType === 'number' && typeof value === 'number' && Number.isFinite(value))
      return <span>{numberFormat.format(value)}</span>;
    if (
      valueType === 'date' &&
      typeof value === 'string' &&
      /^\d{4}-\d{2}-\d{2}(?:T.+)?$/.test(value)
    ) {
      const date = new Date(value);
      if (Number.isFinite(date.getTime()))
        return (
          <span title={value}>
            {(value.length === 10 ? dateFormat : dateTimeFormat).format(date)}
          </span>
        );
    }
    if (
      valueType === 'money' &&
      typeof value === 'object' &&
      value !== null &&
      'amount' in value &&
      'currency' in value
    ) {
      const { amount, currency } = value;
      if (
        (typeof amount === 'number' || (typeof amount === 'string' && amount.trim() !== '')) &&
        Number.isFinite(Number(amount)) &&
        typeof currency === 'string'
      ) {
        try {
          return (
            <span>
              {new Intl.NumberFormat('en-US', { style: 'currency', currency }).format(
                Number(amount),
              )}
            </span>
          );
        } catch {
          // Unknown money shapes fall through to the same JSON view as other invalid values.
        }
      }
    }
    if ((valueType === 'people' || valueType === 'refs') && isIds(value)) {
      return (
        <ul className="space-y-1">
          {value.map((id, index) => (
            <li key={index}>
              {valueType === 'people'
                ? renderPerson
                  ? renderPerson(id)
                  : id
                : renderRef
                  ? renderRef(id)
                  : id}
            </li>
          ))}
        </ul>
      );
    }
    if (valueType === 'list' && isList(value))
      return (
        <ul className="space-y-1">
          {value.map((item, index) => (
            <li key={index}>{item}</li>
          ))}
        </ul>
      );
    return <span className="font-mono text-sm whitespace-pre-wrap">{jsonText(value)}</span>;
  }

  function valueNode(value: unknown, valueType: string): ReactNode {
    const custom = renderValue?.(value, valueType);
    return custom !== undefined ? custom : defaultValue(value, valueType);
  }

  function side(row: FieldDiffRow, kind: 'removed' | 'added'): ReactNode {
    const value = kind === 'removed' ? row.before : row.after;
    const other = kind === 'removed' ? row.after : row.before;
    if (empty(value) && kind === 'removed') return <span className="text-fg-3">Empty</span>;
    const custom = renderValue?.(value, row.value_type);
    // List diffs match occurrences, so removing one of two identical items is still visible.
    if (
      custom === undefined &&
      row.value_type === 'list' &&
      isList(value) &&
      (isList(other) || empty(other)) &&
      value.length > 0
    ) {
      const remaining = isList(other) ? [...other] : [];
      return (
        <ul className="space-y-1">
          {value.map((item, index) => {
            const match = remaining.indexOf(item);
            if (match >= 0) remaining.splice(match, 1);
            return (
              <li key={index}>
                {match >= 0 ? (
                  <span>{item}</span>
                ) : (
                  <ChangeMark kind={kind} showSign>
                    {item}
                  </ChangeMark>
                )}
              </li>
            );
          })}
        </ul>
      );
    }
    const content = custom !== undefined ? custom : defaultValue(value, row.value_type);
    return jsonText(value) === jsonText(other) ? (
      content
    ) : (
      <ChangeMark kind={kind} showSign>
        {content}
      </ChangeMark>
    );
  }

  return (
    <div
      data-slot="field-diff"
      role="region"
      aria-label={caption}
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- Keyboard users must be able to scroll the table horizontally.
      tabIndex={0}
      className={cn('overflow-x-auto rounded-sm border border-line bg-surface', className)}
    >
      <table className="w-full min-w-[640px] border-collapse text-left text-md">
        <caption className="sr-only">{caption}</caption>
        <thead className="bg-sunken text-sm text-fg-2">
          <tr>
            {['Field', 'Before', 'After', 'Source', 'Confidence'].map((label) => (
              <th
                key={label}
                scope="col"
                className="border-b border-line px-3 py-2 font-medium last:text-right"
              >
                {label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.field} className="border-b border-line align-top last:border-b-0">
              <th scope="row" className="px-3 py-2 text-fg font-medium">
                {row.label}
              </th>
              <td className="px-3 py-2 break-words">{side(row, 'removed')}</td>
              <td className="px-3 py-2 break-words">
                {side(row, 'added')}
                {row.edited ? (
                  <div className="mt-2 space-y-1 text-sm text-fg-2">
                    <div className="font-medium">Edited by reviewer</div>
                    <div>
                      <span>Originally proposed:</span> {valueNode(row.proposed, row.value_type)}
                    </div>
                  </div>
                ) : null}
              </td>
              <td className="px-3 py-2 break-words">
                <Source source={row.source} {...(renderRef === undefined ? {} : { renderRef })} />
              </td>
              <td className="px-3 py-2 text-right text-fg-2 tabular-nums">
                {typeof row.confidence === 'number' &&
                Number.isFinite(row.confidence) &&
                row.confidence >= 0 &&
                row.confidence <= 1
                  ? `${String(Math.round(row.confidence * 100))}%`
                  : '—'}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
