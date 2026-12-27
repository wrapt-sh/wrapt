import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  SegmentedControl,
  Textarea,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { archiveGoal, createGoal, invalidateWeb, updateGoal } from '../api';
import { problemOf, firstError, STALE_MESSAGE, type WriteProblem } from '../errors';
import { slugOf } from '../format';
import type { Goal, GoalDefinition, GoalKind, VirtualEvent } from '../types';
import { filterRowsOf, filtersOf, FiltersEditor, type FilterRow } from './FiltersEditor';
import { Choice, Field } from './parts';

const KINDS = [
  { value: 'event', label: 'Event' },
  { value: 'path', label: 'Page path' },
  { value: 'virtual_event', label: 'Virtual event' },
] as const satisfies readonly { value: GoalKind; label: string }[];

interface Parsed {
  event: string;
  filters: FilterRow[];
  pattern: string;
  virtualEvent: string;
}

const parse = (goal: Goal | undefined): Parsed => {
  const d = (goal?.definition ?? {}) as {
    event?: string;
    filters?: Goal['matches']['filters'];
    pattern?: string;
    virtual_event?: string;
  };
  return {
    event: d.event ?? '',
    filters: filterRowsOf(d.filters),
    pattern: d.pattern ?? '',
    virtualEvent: d.virtual_event ?? '',
  };
};

/**
 * The goal dialog (DT5a A10, D2): name, slug, description and a kind switch: an event with
 * filters, a page path pattern (exact or ending in `*`), or one of the property's virtual events.
 */
function GoalForm({
  property,
  item: current,
  virtualEvents,
  writable,
  onClose,
  onReload,
}: {
  property: string;
  item: Goal | undefined;
  virtualEvents: readonly VirtualEvent[];
  writable: boolean;
  onClose: () => void;
  onReload: () => void;
}) {
  const id = useId();
  const [item] = useState(current);
  const editing = item !== undefined;
  const start = parse(item);
  const [name, setName] = useState(item?.name ?? '');
  const [slug, setSlug] = useState(item?.slug ?? '');
  const [slugTouched, setSlugTouched] = useState(false);
  const [description, setDescription] = useState(item?.description ?? '');
  const [kind, setKind] = useState<GoalKind>(item?.kind ?? 'event');
  const [event, setEvent] = useState(start.event);
  const [filters, setFilters] = useState<FilterRow[]>(start.filters);
  const [pattern, setPattern] = useState(start.pattern);
  const [virtualEvent, setVirtualEvent] = useState(start.virtualEvent);
  const [problem, setProblem] = useState<WriteProblem>();
  const [local, setLocal] = useState<Record<string, string>>({});
  const [confirming, setConfirming] = useState(false);

  const definition = (): GoalDefinition =>
    kind === 'event'
      ? { event: event.trim(), filters: filtersOf(filters) }
      : kind === 'path'
        ? { pattern: pattern.trim() }
        : { virtual_event: virtualEvent };

  const save = useMutation({
    mutationFn: () =>
      item
        ? updateGoal(property, item.slug, item.version, {
            name: name.trim(),
            description: description.trim(),
            kind,
            definition: definition(),
          })
        : createGoal(property, {
            slug,
            name: name.trim(),
            description: description.trim(),
            kind,
            definition: definition(),
          }),
    onSuccess: onClose,
    onError: (error) => {
      setProblem(problemOf(error));
    },
  });
  const archive = useMutation({
    mutationFn: () => {
      if (!item) throw new Error('nothing to archive');
      return archiveGoal(property, item.slug, item.version);
    },
    onSuccess: onClose,
    onError: (error) => {
      setProblem(problemOf(error));
      setConfirming(false);
    },
  });

  const fields = problem?.fields ?? new Map<string, string>();
  const busy = save.isPending || archive.isPending;
  // Choices: the live virtual events, plus the one the goal already points at.
  const options = virtualEvents
    .filter((v) => v.archived_at == null || v.slug === start.virtualEvent)
    .map((v) => ({ value: v.slug, label: v.name }));

  const submit = (): void => {
    setProblem(undefined);
    const errors: Record<string, string> = {};
    if (name.trim() === '') errors['name'] = 'Add a name.';
    if (!editing && slug === '') errors['slug'] = 'Add a slug.';
    if (kind === 'event' && event.trim() === '') errors['event'] = 'Add the event name.';
    if (kind === 'path' && pattern.trim() === '') errors['pattern'] = 'Add a path.';
    if (kind === 'virtual_event' && virtualEvent === '')
      errors['virtual'] = 'Choose a virtual event.';
    setLocal(errors);
    if (Object.keys(errors).length === 0) save.mutate();
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (writable) submit();
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">
          {editing ? (writable ? 'Edit goal' : item.name) : 'New goal'}
        </DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          {editing
            ? `Goal ${item.slug}.`
            : 'A conversion: an event, a page visit or a virtual event.'}
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        {problem?.stale ? (
          <p
            role="alert"
            className="flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm"
          >
            <span>{STALE_MESSAGE}</span>
            <Button type="button" size="sm" onClick={onReload}>
              Reload
            </Button>
          </p>
        ) : null}
        <Field label="Name" id={`${id}-name`} error={firstError(fields, '/name') ?? local['name']}>
          <Input
            id={`${id}-name`}
            value={name}
            disabled={!writable}
            aria-invalid={fields.has('/name') || undefined}
            placeholder="Signed up"
            onChange={(e) => {
              setName(e.target.value);
              if (!editing && !slugTouched) setSlug(slugOf(e.target.value));
            }}
          />
        </Field>
        <Field label="Slug" id={`${id}-slug`} error={firstError(fields, '/slug') ?? local['slug']}>
          <Input
            id={`${id}-slug`}
            className="font-mono"
            value={slug}
            readOnly={editing}
            disabled={!writable && !editing}
            aria-invalid={fields.has('/slug') || undefined}
            placeholder="signed_up"
            onChange={(e) => {
              setSlug(e.target.value);
              setSlugTouched(true);
            }}
          />
        </Field>
        <Field
          label="Description"
          id={`${id}-description`}
          error={firstError(fields, '/description')}
        >
          <Textarea
            id={`${id}-description`}
            value={description}
            disabled={!writable}
            rows={2}
            onChange={(e) => {
              setDescription(e.target.value);
            }}
          />
        </Field>
        <div className="flex flex-col gap-[5px]">
          <span className="text-sm font-medium text-fg-2">Kind</span>
          {writable ? (
            <SegmentedControl
              label="Goal kind"
              options={KINDS}
              value={kind}
              onValueChange={setKind}
            />
          ) : (
            <p className="text-sm">{KINDS.find((k) => k.value === kind)?.label}</p>
          )}
          {fields.has('/kind') ? (
            <p className="text-xs text-bad-ink">{fields.get('/kind')}</p>
          ) : null}
        </div>
        {kind === 'event' ? (
          <>
            <Field
              label="Event name"
              id={`${id}-event`}
              error={firstError(fields, '/definition/event') ?? local['event']}
            >
              <Input
                id={`${id}-event`}
                className="font-mono"
                value={event}
                disabled={!writable}
                aria-invalid={fields.has('/definition/event') || undefined}
                placeholder="signup_completed"
                onChange={(e) => {
                  setEvent(e.target.value);
                }}
              />
            </Field>
            <FiltersEditor
              filters={filters}
              onChange={setFilters}
              errors={fields}
              prefix="/definition/filters"
              disabled={!writable}
            />
          </>
        ) : null}
        {kind === 'path' ? (
          <Field
            label="Path pattern"
            id={`${id}-pattern`}
            hint="An exact path, or a prefix ending in *, such as /docs/*."
            error={firstError(fields, '/definition/pattern') ?? local['pattern']}
          >
            <Input
              id={`${id}-pattern`}
              className="font-mono"
              value={pattern}
              disabled={!writable}
              aria-invalid={fields.has('/definition/pattern') || undefined}
              placeholder="/docs/*"
              onChange={(e) => {
                setPattern(e.target.value);
              }}
            />
          </Field>
        ) : null}
        {kind === 'virtual_event' ? (
          <Field
            label="Virtual event"
            id={`${id}-virtual`}
            error={firstError(fields, '/definition/virtual_event') ?? local['virtual']}
          >
            {options.length === 0 ? (
              <p className="text-sm text-fg-3">
                No virtual events yet. Create one in Events first.
              </p>
            ) : (
              <Choice
                label="Virtual event"
                value={virtualEvent}
                options={options}
                disabled={!writable}
                invalid={fields.has('/definition/virtual_event')}
                onChange={setVirtualEvent}
              />
            )}
          </Field>
        ) : null}
        {(problem?.other ?? []).map((text) => (
          <p key={text} role="alert" className="text-sm text-bad-ink">
            {text}
          </p>
        ))}
      </DialogBody>
      <DialogFooter>
        {confirming ? (
          <>
            <span className="mr-auto self-center text-sm">
              Archive {item?.name}? It leaves the list.
            </span>
            <Button
              type="button"
              onClick={() => {
                setConfirming(false);
              }}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="primary"
              disabled={busy}
              onClick={() => {
                setProblem(undefined);
                archive.mutate();
              }}
            >
              Archive
            </Button>
          </>
        ) : (
          <>
            {editing && writable ? (
              <Button
                type="button"
                className="mr-auto"
                onClick={() => {
                  setConfirming(true);
                }}
              >
                Archive goal
              </Button>
            ) : null}
            <Button type="button" onClick={onClose}>
              {writable ? 'Cancel' : 'Close'}
            </Button>
            {writable ? (
              <Button type="submit" variant="primary" disabled={busy}>
                {editing ? 'Save' : 'Create goal'}
              </Button>
            ) : null}
          </>
        )}
      </DialogFooter>
    </form>
  );
}

export function GoalDialog({
  open,
  property,
  slug,
  goals,
  virtualEvents,
  writable,
  onClose,
}: {
  open: boolean;
  property: string;
  slug: string | undefined;
  goals: readonly Goal[];
  virtualEvents: readonly VirtualEvent[];
  writable: boolean;
  onClose: () => void;
}) {
  const item = slug === undefined ? undefined : goals.find((g) => g.slug === slug);
  const [nonce, setNonce] = useState(0);
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <GoalForm
          key={`${slug ?? 'new'}:${String(nonce)}`}
          property={property}
          item={item}
          virtualEvents={virtualEvents}
          writable={writable}
          onClose={onClose}
          onReload={() => {
            void invalidateWeb().then(() => {
              setNonce((n) => n + 1);
            });
          }}
        />
      </DialogContent>
    </Dialog>
  );
}
