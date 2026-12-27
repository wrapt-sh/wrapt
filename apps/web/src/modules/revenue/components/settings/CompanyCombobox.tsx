import { Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { usePluginEnabled } from '@/shell/sdk';
import { companySearchQuery, type CompanyHit } from '../../api';

/**
 * A search box over the CRM's companies (`GET /companies?q=`, the call the CRM screens make): type
 * a name, pick one, `onPick` gets its key and name. WAI-ARIA combobox with a listbox; arrows move,
 * Enter picks. Names only; keys are never shown.
 */
export function CompanyCombobox({
  label,
  onPick,
}: {
  label: string;
  onPick: (company: CompanyHit) => void;
}) {
  // The companies are the CRM's: no search while that plugin is not enabled (PL7).
  const crm = usePluginEnabled('crm');
  const [text, setText] = useState('');
  const [active, setActive] = useState(0);
  const listId = useId();
  const search = text.trim();
  const result = useQuery({ ...companySearchQuery(search), enabled: crm && search !== '' });
  const items = search === '' ? [] : (result.data?.items ?? []);
  const option = (index: number) => `${listId}-${String(index)}`;
  return (
    <div className="relative min-w-[260px]">
      <Input
        type="text"
        role="combobox"
        aria-label={label}
        aria-autocomplete="list"
        aria-expanded={search !== ''}
        aria-controls={listId}
        {...(items[active] ? { 'aria-activedescendant': option(active) } : {})}
        autoComplete="off"
        value={text}
        disabled={!crm}
        placeholder={crm ? 'Company name' : 'The CRM is not enabled'}
        onChange={(event) => {
          setText(event.target.value);
          setActive(0);
        }}
        onKeyDown={(event) => {
          if (event.key === 'ArrowDown') {
            event.preventDefault();
            setActive((i) => Math.min(i + 1, items.length - 1));
          } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setActive((i) => Math.max(i - 1, 0));
          } else if (event.key === 'Enter') {
            const picked = items[active];
            if (picked) {
              event.preventDefault();
              onPick(picked);
            }
          }
        }}
      />
      <ul
        id={listId}
        role="listbox"
        aria-label={`${label} results`}
        hidden={search === ''}
        className="mt-1 max-h-56 overflow-auto rounded-sm border border-line bg-surface"
      >
        {items.map((company, index) => (
          // Keys are handled on the combobox input (`aria-activedescendant`), as the pattern wants.
          // eslint-disable-next-line jsx-a11y/click-events-have-key-events
          <li
            key={company.key}
            id={option(index)}
            role="option"
            aria-selected={index === active}
            className="cursor-pointer px-2.5 py-1.5 text-md aria-selected:bg-hover"
            onMouseEnter={() => {
              setActive(index);
            }}
            onMouseDown={(event) => {
              event.preventDefault();
            }}
            onClick={() => {
              onPick(company);
            }}
          >
            {company.name}
          </li>
        ))}
        {search !== '' && result.isSuccess && items.length === 0 ? (
          <li role="presentation" className="px-2.5 py-1.5 text-fg-3">
            No company matches.
          </li>
        ) : null}
      </ul>
    </div>
  );
}
