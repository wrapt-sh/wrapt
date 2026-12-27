import { Button, Icon, Input, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { ListFilter as FilterIcon, Search } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

/** One thing the filter box can narrow by: its words and the DSL name it types. */
export interface FilterField {
  label: string;
  /** The platform query name, for example `stage` or `custom.seats`. */
  name: string;
}

/**
 * The filter box of a list (CRM-FR-27): the platform query syntax as text (`stage:pilot
 * custom.seats:>20`), kept in the URL (`q`) after a short pause, with an "Add filter" menu that
 * types the field's name for whoever does not know it. A refusal from the server shows under it.
 */
export function ListFilter({
  label,
  value,
  onChange,
  fields = [],
  error,
}: {
  /** Accessible name and placeholder, for example "Filter companies". */
  label: string;
  value: string;
  onChange: (value: string) => void;
  fields?: readonly FilterField[];
  error?: string | undefined;
}) {
  const [text, setText] = useState(value);
  const [from, setFrom] = useState(value);
  const input = useRef<HTMLInputElement>(null);
  if (from !== value) {
    setFrom(value);
    setText(value);
  }
  useEffect(() => {
    if (text === value) return;
    const timer = setTimeout(() => {
      onChange(text.trim());
    }, 250);
    return () => {
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only a new text restarts the pause
  }, [text]);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center gap-2">
        <div className="relative w-full max-w-sm">
          <Icon
            icon={Search}
            className="pointer-events-none absolute top-1.5 left-2.25 text-fg-3"
          />
          <Input
            ref={input}
            type="search"
            aria-label={label}
            placeholder={label}
            aria-invalid={error ? true : undefined}
            className="h-control pl-7.5"
            value={text}
            onChange={(event) => {
              setText(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Escape' && text !== '') {
                event.preventDefault();
                setText('');
                onChange('');
              }
            }}
          />
        </div>
        {fields.length > 0 ? (
          <Menu>
            <MenuTrigger render={<Button size="sm" variant="ghost" />}>
              <Icon icon={FilterIcon} size={13} />
              Add filter
            </MenuTrigger>
            <MenuContent>
              {fields.map((field) => (
                <MenuItem
                  key={field.name}
                  onClick={() => {
                    setText((t) => `${t.trim() === '' ? '' : `${t.trim()} `}${field.name}:`);
                    requestAnimationFrame(() => input.current?.focus());
                  }}
                >
                  {field.label}
                </MenuItem>
              ))}
            </MenuContent>
          </Menu>
        ) : null}
      </div>
      {error ? (
        <p role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      ) : null}
    </div>
  );
}
