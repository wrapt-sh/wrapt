import { Icon } from '@wrapt/ui';
import { Lock } from 'lucide-react';
import type { ReactNode } from 'react';
import { GRANT_CLASSES } from '../admin/grants/grants';
import { EntityChip } from '../entity/EntityChip';
import { EntityLink } from '../entity/EntityLink';
import { PersonName } from '../people/sdk';
import type { DirectoryPeek } from './directory-api';
import { day } from './MergeRow';

type Identifier = DirectoryPeek['identifiers'][number];
type Source = Identifier['sources'][number];
type Plugins = readonly Pick<Source, 'plugin' | 'name'>[];
type Attribute = DirectoryPeek['attributes'][number];
type SectionValue = DirectoryPeek['sections'][number]['fields'][number]['value'];

/** Whether a plugin counts as off here: for the instance, or for the project of the page. */
export type IsOff = (plugin: string, state: string) => boolean;

/** The mockup's `.tag`, which may take more than one line. */
export const TAG =
  'inline-flex min-h-5.5 items-center rounded-sm bg-sunken px-2 py-0.5 text-sm text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** A plugin that knows something, "(off)" when it is not in use, with a faint detail. */
export function PluginTag({
  plugin,
  detail,
  isOff,
}: {
  plugin: { plugin: string; name: string; state: string };
  detail?: string | undefined;
  isOff: IsOff;
}) {
  return (
    <span className={TAG}>
      {plugin.name}
      {isOff(plugin.plugin, plugin.state) ? ' (off)' : ''}
      {detail ? <span className="ml-[5px] text-fg-3">{detail}</span> : null}
    </span>
  );
}

const Tags = ({ children }: { children: ReactNode }) => (
  <span className="flex flex-wrap gap-[5px]">{children}</span>
);

/** The mockup's `.dir-id`: a value over the plugins that state it; a line between two rows. */
function Row({ value, tags }: { value: ReactNode; tags: ReactNode }) {
  return (
    <li className="flex flex-col items-start gap-1 border-t border-line py-1.5 first:border-t-0">
      <span className="text-md wrap-anywhere">{value}</span>
      {tags}
    </li>
  );
}

/** The rows of one section. */
export const Rows = ({ children }: { children: ReactNode }) => (
  <ul className="flex flex-col gap-2">{children}</ul>
);

/** `revenue` → "Revenue data"; a class a plugin declared is that plugin's data. */
function className(id: string, sources: Plugins): string {
  const known = GRANT_CLASSES.find((c) => c.id === id)?.label;
  if (known !== undefined) return /(data|recordings)$/.test(known) ? known : `${known} data`;
  const plugin = id.split(':')[0];
  return `${sources.find((s) => s.plugin === plugin)?.name ?? "another plugin's"} data`;
}

/** What a hidden value is and what would open it. `sources` name the plugins behind its classes. */
export function HiddenText({
  label,
  needs,
  sources,
}: {
  label: string;
  needs: readonly string[];
  sources: Plugins;
}) {
  const classes = [...new Set(needs.map((id) => className(id, sources)))].join(' or ');
  return (
    <>
      <Icon icon={Lock} size={14} className="flex-none" />
      <span>
        {label} · hidden: needs access to {classes}
      </span>
    </>
  );
}

/** A value the reader may not see. */
function HiddenRow({
  label,
  needs,
  sources,
}: {
  label: string;
  needs: readonly string[];
  sources: readonly Source[];
}) {
  return (
    <li className="flex flex-col items-start gap-1 border-t border-line py-1.5 text-md text-fg-3 first:border-t-0">
      <HiddenText label={label} needs={needs} sources={sources} />
    </li>
  );
}

/** How a plugin came to an address, in words; the other ways say nothing to a reader. */
const METHODS: Readonly<Record<string, string>> = {
  form: 'form',
  meeting: 'guest',
  manual: 'by hand',
};

const KINDS: Readonly<Record<string, string>> = { email: 'Email', domain: 'Domain' };

export function IdentifierRow({
  identifier,
  organization,
  isOff,
}: {
  identifier: Identifier;
  organization: boolean;
  isOff: IsOff;
}) {
  const { kind, label, value, hidden, sources } = identifier;
  if (hidden || value == null)
    return (
      <HiddenRow
        label={label ?? KINDS[kind] ?? 'Identifier'}
        needs={hidden?.needs ?? []}
        sources={sources}
      />
    );
  return (
    <Row
      value={
        label && !organization ? (
          `${label} ${value}`
        ) : (
          <span className="font-mono">{label ? `${label} ${value}` : value}</span>
        )
      }
      tags={
        <Tags>
          {sources.map((s) => (
            <PluginTag
              key={s.plugin}
              plugin={s}
              isOff={isOff}
              detail={
                kind === 'email'
                  ? [METHODS[s.method], day(s.since)].filter(Boolean).join(', ')
                  : undefined
              }
            />
          ))}
        </Tags>
      }
    />
  );
}

const RELATIONS: Readonly<Record<string, string>> = {
  works_at: 'Works at',
  belongs_to: 'Belongs to',
  billed_as: 'Billed as',
};

export function RelationRow({
  relation,
  isOff,
}: {
  relation: DirectoryPeek['relations'][number];
  isOff: IsOff;
}) {
  const { ref, name } = relation.target;
  return (
    <Row
      value={
        <>
          {RELATIONS[relation.kind] ?? 'Related to'} <span className="font-mono">{ref}</span>{' '}
          <EntityLink refId={ref} className="text-accent-ink underline">
            {name ?? 'No name'}
          </EntityLink>
        </>
      }
      tags={
        <Tags>
          {relation.sources.map((s) => (
            <PluginTag key={s.plugin} plugin={s} isOff={isOff} />
          ))}
        </Tags>
      }
    />
  );
}

/** A field value as its type reads: a person by name, a date as a date, never raw JSON. */
function AttributeValue({ type, value }: { type: Attribute['type']; value: unknown }) {
  if (Array.isArray(value)) return <>{value.map(String).join(', ')}</>;
  if (typeof value === 'boolean') return <>{value ? 'Yes' : 'No'}</>;
  if (typeof value === 'number') return <>{value.toLocaleString('en-US')}</>;
  if (typeof value !== 'string') return <>Not set</>;
  if (type === 'user') return <PersonName userId={value} />;
  if (type === 'ref') return <EntityChip refId={value} />;
  if (type === 'date') return <>{day(value)}</>;
  if (type === 'url' && /^https?:\/\//i.test(value))
    return (
      <a href={value} target="_blank" rel="noreferrer" className="text-accent-ink underline">
        {value}
      </a>
    );
  return <>{value}</>;
}

/** A field a plugin added, in the style of the identifiers. */
export function AttributeRow({ attribute, isOff }: { attribute: Attribute; isOff: IsOff }) {
  const { label, type, value, hidden, source } = attribute;
  if (hidden) return <HiddenRow label={label} needs={hidden.needs} sources={[source]} />;
  return (
    <Row
      value={
        <>
          {label} <AttributeValue type={type} value={value} />
        </>
      }
      tags={
        <Tags>
          <PluginTag plugin={source} isOff={isOff} />
        </Tags>
      }
    />
  );
}

/** A product account of an organization, with the fields plugins added to it below. */
export function AccountRows({
  account,
  isOff,
}: {
  account: DirectoryPeek['accounts'][number];
  isOff: IsOff;
}) {
  if (account.hidden || account.value == null)
    return (
      <HiddenRow
        label="Product account"
        needs={account.hidden?.needs ?? []}
        sources={account.sources}
      />
    );
  return (
    <>
      <Row
        value={<span className="font-mono">{account.value}</span>}
        tags={
          <Tags>
            {account.sources.map((s) => (
              <PluginTag key={s.plugin} plugin={s} isOff={isOff} />
            ))}
          </Tags>
        }
      />
      {account.attributes.map((a) => (
        <AttributeRow key={a.key} attribute={a} isOff={isOff} />
      ))}
    </>
  );
}

/** `64000, usd` → `USD 640`; the minor unit is the currency's own. */
function money(minor: number, currency: string): string {
  const code = currency.toUpperCase();
  const digits =
    new Intl.NumberFormat('en-US', { style: 'currency', currency: code }).resolvedOptions()
      .maximumFractionDigits ?? 2;
  const amount = minor / 10 ** digits;
  return `${code} ${amount.toLocaleString('en-US', {
    minimumFractionDigits: Number.isInteger(amount) ? 0 : digits,
    maximumFractionDigits: digits,
  })}`;
}

/** A line of a plugin's section. */
export function SectionText({ value }: { value: SectionValue }) {
  switch (value.type) {
    case 'text':
      return <>{value.value}</>;
    case 'number':
      return <>{value.value.toLocaleString('en-US')}</>;
    case 'date':
      return <>{day(value.value)}</>;
    case 'money':
      return <span className="font-mono">{money(value.minor, value.currency)}</span>;
  }
}
