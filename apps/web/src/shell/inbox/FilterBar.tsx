import {
  Button,
  Checkbox,
  Input,
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuTrigger,
} from '@wrapt/ui';
import { useId, useState } from 'react';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { SavedViewMenu } from '@/shell/views/SavedViewMenu';
import type { SavedView } from '@/shell/views/api';
import { moduleIsHere } from '@/shell/plugins/missing';
import type { ModuleRegistry } from '@/shell/registry';
import { INBOX_MODULES } from '@/shell/routes/search-params';
import { useShellServices } from '@/shell/services';
import type { InboxFilters } from './filters';
import { filtersToQuery } from './filters';
import { classLabels, severityLabels } from './labels';
import type { InboxTab } from './api';

/** The filter's modules by id: those the core names, then those of the other plugins. */
function moduleOptions(registry: ModuleRegistry): Record<string, string> {
  const known: readonly string[] = INBOX_MODULES;
  return Object.fromEntries([
    ...known
      .filter((id) => moduleIsHere(id, registry))
      .map((id): [string, string] => [id, id.charAt(0).toUpperCase() + id.slice(1)]),
    ...registry.modules
      .filter((m) => !known.includes(m.id))
      .map((m): [string, string] => [m.id, m.label]),
  ]);
}

function FilterPicker({
  label,
  searchLabel,
  options,
  values,
  onChange,
}: {
  label: string;
  searchLabel: string;
  options: Record<string, string>;
  values: readonly string[];
  onChange: (values: string[]) => void;
}) {
  const [open, setOpen] = useState(false),
    [term, setTerm] = useState('');
  useShortcutScope(`overlay:inbox-filter-${label}`, open);
  return (
    <Menu open={open} onOpenChange={setOpen}>
      <MenuTrigger render={<Button size="sm" variant="ghost" />} aria-label={label}>
        {label}
        {values.length > 0 && <span className="ml-1 text-xs text-fg-2">{values.length}</span>}
      </MenuTrigger>
      <MenuContent>
        <div className="p-1">
          <Input
            aria-label={searchLabel}
            value={term}
            onChange={(event) => {
              setTerm(event.target.value);
            }}
            placeholder="Filter…"
            onKeyDown={(event) => {
              event.stopPropagation();
            }}
          />
        </div>
        {Object.entries(options)
          .filter(([, name]) => name.toLowerCase().includes(term.toLowerCase()))
          .map(([key, name]) => (
            <MenuCheckboxItem
              key={key}
              checked={values.includes(key)}
              closeOnClick={false}
              onCheckedChange={(checked) => {
                onChange(checked ? [...values, key] : values.filter((value) => value !== key));
              }}
            >
              {name}
            </MenuCheckboxItem>
          ))}
      </MenuContent>
    </Menu>
  );
}
export function FilterBar({
  filters,
  tab,
  onChange,
  onApply,
  count,
}: {
  filters: InboxFilters;
  tab: InboxTab;
  onChange: (filters: InboxFilters) => void;
  onApply: (view: SavedView) => void;
  count: number;
}) {
  const checkboxId = useId();
  const { registry } = useShellServices();
  return (
    <div
      role="region"
      aria-label="Inbox filters"
      className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2"
    >
      <label htmlFor={checkboxId} className="mr-1 flex items-center gap-2 text-sm text-fg-2">
        <Checkbox
          id={checkboxId}
          checked={filters.unread}
          onCheckedChange={(unread) => {
            onChange({ ...filters, unread });
          }}
        />
        Unread only
      </label>
      <FilterPicker
        label="Class"
        searchLabel="Filter classes"
        options={classLabels}
        values={filters.classes}
        onChange={(values) => {
          onChange({ ...filters, classes: values as InboxFilters['classes'] });
        }}
      />
      <FilterPicker
        label="Severity"
        searchLabel="Filter severities"
        options={severityLabels}
        values={filters.severities}
        onChange={(values) => {
          onChange({ ...filters, severities: values as InboxFilters['severities'] });
        }}
      />
      <FilterPicker
        label="Module"
        searchLabel="Filter modules"
        options={moduleOptions(registry)}
        values={filters.modules}
        onChange={(modules) => {
          onChange({ ...filters, modules });
        }}
      />
      <SavedViewMenu
        collection="inbox"
        query={filtersToQuery(filters)}
        layout={{ tab }}
        onApply={onApply}
      />
      <span role="status" className="ml-auto text-sm text-fg-2 tabular-nums">
        {count} {count === 1 ? 'match' : 'matches'}
      </span>
    </div>
  );
}
