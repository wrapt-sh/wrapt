import {
  Avatar,
  Button,
  cn,
  Command,
  CommandEmpty,
  CommandInput,
  CommandList,
  CommandStatus,
  Icon,
  Popover,
  PopoverContent,
  PopoverTrigger,
} from '@wrapt/ui';
import { useQueries } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Check, ChevronsUpDown, X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import type { Person } from './api';
import { PersonAvatar } from './PersonAvatar';
import { PersonChip } from './PersonChip';
import { PersonName, usePersonName } from './PersonName';
import { peopleSearchQuery } from './queries';

interface PeoplePickerCommon {
  label: string;
  placeholder?: string;
  disabled?: boolean;
  id?: string;
  className?: string;
}
export type PeoplePickerProps = PeoplePickerCommon &
  (
    | {
        multiple?: false;
        value: string | null;
        onChange: (id: string | null) => void;
        allowNone?: boolean;
        noneLabel?: string;
      }
    | { multiple: true; value: readonly string[]; onChange: (ids: string[]) => void }
  );

function RemovablePerson({
  userId,
  disabled,
  remove,
}: {
  userId: string;
  disabled: boolean;
  remove: () => void;
}) {
  const { name } = usePersonName(userId);
  return (
    <span className="inline-flex items-center gap-1 rounded-sm bg-sunken py-0.5 pl-1 pr-0.5 text-sm">
      <PersonChip userId={userId} />
      <Button
        type="button"
        size="icon-sm"
        variant="ghost"
        aria-label={`Remove ${name}`}
        disabled={disabled}
        onClick={remove}
      >
        <Icon icon={X} />
      </Button>
    </span>
  );
}

/**
 * A controlled directory picker. In WK1b's task assignee field, wrap the SDK's lazy component in
 * `Suspense`: `<PeoplePicker label="Assignee" value={task.assignee_id} onChange={…} allowNone />`.
 * For several people: `<PeoplePicker label="Participants" multiple value={ids} onChange={setIds} />`.
 * Values are user ids; inactive or inaccessible selections keep the directory's fallback wording.
 */
export function PeoplePicker(props: PeoplePickerProps) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const disabled = props.disabled === true;
  const selected = props.multiple ? props.value : props.value ? [props.value] : [];
  return (
    <Popover
      open={open && !disabled}
      onOpenChange={(next) => {
        if (!disabled) setOpen(next);
      }}
    >
      {/* The mockup's `.psel`: the person's avatar beside a select-styled control (ID2). */}
      <div
        className={cn('inline-flex min-h-control flex-wrap items-center gap-2', props.className)}
      >
        {!props.multiple && props.value && <PersonAvatar userId={props.value} />}
        {props.multiple &&
          selected.map((userId) => (
            <RemovablePerson
              key={userId}
              userId={userId}
              disabled={disabled}
              remove={() => {
                if (!disabled) props.onChange(props.value.filter((id) => id !== userId));
              }}
            />
          ))}
        <PopoverTrigger
          ref={trigger}
          className="flex h-control max-w-[240px] min-w-0 items-center justify-between gap-2 rounded-sm border border-line-control bg-surface px-2.25 text-md text-fg outline-none select-none hover:border-fg-3 focus-visible:border-accent focus-visible:[box-shadow:var(--ring-focus)] disabled:cursor-default disabled:opacity-50"
          id={props.id}
          role="combobox"
          aria-autocomplete="none"
          aria-label={props.label}
          disabled={disabled}
          onKeyDown={(event) => {
            if (!disabled && event.key === 'ArrowDown') {
              event.preventDefault();
              setOpen(true);
            }
          }}
        >
          {!props.multiple && props.value ? (
            <PersonName userId={props.value} className="min-w-0 truncate" />
          ) : selected.length ? (
            'Add people'
          ) : (
            <span className="text-fg-3">{props.placeholder ?? 'No one'}</span>
          )}
          <Icon icon={ChevronsUpDown} size={14} className="text-fg-3" />
        </PopoverTrigger>
      </div>
      {open && !disabled && (
        <PopoverContent
          aria-label={props.label}
          className="w-80 gap-0 overflow-hidden p-0"
          initialFocus={true}
          finalFocus={trigger}
        >
          <PickerOptions
            {...props}
            close={() => {
              setOpen(false);
            }}
          />
        </PopoverContent>
      )}
    </Popover>
  );
}

type PickerOption = { id: string; person: Person | null; me?: boolean };

function PickerOptions(props: PeoplePickerProps & { close: () => void }) {
  const { api, user } = useRouter().options.context.shell;
  const [query, setQuery] = useState('');
  const [debounced, setDebounced] = useState('');
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebounced(query);
    }, 150);
    return () => {
      clearTimeout(timer);
    };
  }, [query]);
  // Detaching the old observer as soon as input changes cancels its stale request during debounce.
  const options = peopleSearchQuery(api, { q: debounced, limit: 20 });
  const queries: (typeof options)[] = query === debounced ? [options] : [];
  const result = useQueries({ queries })[0];
  const emptyQuery = query.trim() === '';
  const self: Person = {
    id: user.id,
    handle: user.handle,
    display_name: user.name,
    avatar_url: null,
    active: true,
  };
  const people = result?.isSuccess ? result.data.items.filter((person) => person.active) : [];
  const items: PickerOption[] = [
    ...(!props.multiple && props.allowNone && emptyQuery ? [{ id: 'none', person: null }] : []),
    ...(emptyQuery ? [{ id: self.id, person: self, me: true }] : []),
    ...people
      .filter((person) => !emptyQuery || person.id !== user.id)
      .map((person) => ({ id: person.id, person })),
  ];
  const selected = new Set(props.multiple ? props.value : props.value ? [props.value] : []);
  return (
    <Command
      groups={[{ id: 'people', label: 'People', items }]}
      value={query}
      onValueChange={setQuery}
      multiselectable={props.multiple === true}
      selectedIds={selected}
      onSelect={(_id, option) => {
        if (props.disabled) return;
        if (props.multiple) {
          if (option.person)
            props.onChange(
              selected.has(option.id)
                ? props.value.filter((id) => id !== option.id)
                : [...props.value, option.id],
            );
        } else {
          props.onChange(option.person?.id ?? null);
          props.close();
        }
      }}
      renderItem={(option) =>
        option.person ? (
          <>
            <Avatar
              name={option.person.display_name}
              seed={option.id}
              size="sm"
              title={option.person.display_name}
            />
            <span className="min-w-0 flex-1 truncate">
              {option.person.display_name}{' '}
              {option.me && <span className="text-xs text-fg-2">Me </span>}
              <span className="text-xs text-fg-2">{option.person.handle}</span>
            </span>
            {selected.has(option.id) && <Icon icon={Check} className="text-fg-2" />}
          </>
        ) : (
          <span>{!props.multiple ? (props.noneLabel ?? 'No one') : ''}</span>
        )
      }
    >
      <CommandInput
        aria-label="Search people"
        placeholder="Search people…"
        onKeyDown={(event) => {
          if (
            event.key === 'Backspace' &&
            query === '' &&
            props.multiple &&
            props.value.length &&
            !event.nativeEvent.isComposing
          ) {
            event.preventDefault();
            props.onChange(props.value.slice(0, -1));
          }
        }}
      />
      <CommandStatus>
        {query !== debounced || result?.isPending
          ? 'Searching…'
          : result?.isError
            ? 'Could not load people'
            : `${String(items.length)} results`}
      </CommandStatus>
      <CommandEmpty>
        {result?.isError
          ? 'Could not load people'
          : query !== debounced || result?.isPending
            ? 'Searching…'
            : 'No people found'}
      </CommandEmpty>
      <div className="flex max-h-72 min-h-0 flex-col">
        <CommandList aria-label="People" />
      </div>
    </Command>
  );
}
