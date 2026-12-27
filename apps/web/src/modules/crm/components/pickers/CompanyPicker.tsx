import { PickerList, type PickerOption } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useMemo, useState } from 'react';
import { companyRowsQuery } from '../../api';
import type { PickerBaseProps } from './picker-types';

export interface CompanyPickerProps extends PickerBaseProps {
  /** The picked company's key. */
  value: string | undefined;
  onPick: (key: string) => void;
}

/** Companies by name, found as you type (the first 20 matches); keys never show. */
export function CompanyPicker({
  value,
  onPick,
  focusOnOpen,
  onBack,
  onEscape,
}: CompanyPickerProps) {
  const [text, setText] = useState('');
  const rows = useQuery(companyRowsQuery({ q: text.trim(), limit: 20 }));
  const options = useMemo<PickerOption[]>(
    () =>
      (rows.data?.items ?? []).map((company) => ({
        value: company.key,
        label: company.name,
        ...(company.primary_domain ? { keywords: company.primary_domain } : {}),
      })),
    [rows.data],
  );
  return (
    <PickerList
      label="Find company…"
      options={options}
      selected={value === undefined ? [] : [value]}
      query={text}
      onQueryChange={setText}
      emptyText={rows.isLoading ? 'Loading…' : 'No companies'}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={onPick}
    />
  );
}
