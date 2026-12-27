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
  Textarea,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { archiveVirtualEvent, createVirtualEvent, invalidateWeb, updateVirtualEvent } from '../api';
import { problemOf, firstError, STALE_MESSAGE, type WriteProblem } from '../errors';
import { EVENT_TYPES, goalsUsing, slugOf } from '../format';
import type { Goal, VirtualEvent, VirtualEventBase } from '../types';
import { Choice, Field } from './parts';
import { blankRule, newRuleId, RulesEditor, type RuleRow } from './RulesEditor';

const rowsOf = (item: VirtualEvent | undefined): RuleRow[] =>
  item
    ? item.rules.map((r) => ({ id: newRuleId(), field: r.field, op: r.op, value: r.value }))
    : [blankRule()];

/**
 * The virtual-event dialog (DT5a A10, D3): name, slug (derived from the name until edited, fixed
 * when editing), description, event type and the rules. Server `422` errors show at their fields,
 * `412` offers Reload, `409 in_use` names the goals that use the event. Without write access it is
 * read only.
 */
function VirtualEventForm({
  property,
  item: current,
  goals,
  writable,
  onClose,
  onReload,
}: {
  property: string;
  item: VirtualEvent | undefined;
  goals: readonly Goal[];
  writable: boolean;
  onClose: () => void;
  onReload: () => void;
}) {
  const id = useId();
  // The row as it was when the form opened: its version is the `If-Match` of the save, so a
  // refetch in the background never lets stale edits overwrite a newer row.
  const [item] = useState(current);
  const editing = item !== undefined;
  const [name, setName] = useState(item?.name ?? '');
  const [slug, setSlug] = useState(item?.slug ?? '');
  const [slugTouched, setSlugTouched] = useState(false);
  const [description, setDescription] = useState(item?.description ?? '');
  const [event, setEvent] = useState<VirtualEventBase>(item?.event ?? '$click');
  const [rules, setRules] = useState<RuleRow[]>(() => rowsOf(item));
  const [problem, setProblem] = useState<WriteProblem>();
  const [local, setLocal] = useState<string>();
  const [confirming, setConfirming] = useState(false);

  const body = () => ({
    name: name.trim(),
    description: description.trim(),
    event,
    rules: rules.map(({ field, op, value }) => ({ field, op, value })),
  });

  const save = useMutation({
    mutationFn: () =>
      item
        ? updateVirtualEvent(property, item.slug, item.version, body())
        : createVirtualEvent(property, { ...body(), slug }),
    onSuccess: onClose,
    onError: (error) => {
      setProblem(problemOf(error));
    },
  });
  const archive = useMutation({
    mutationFn: () => {
      if (!item) throw new Error('nothing to archive');
      return archiveVirtualEvent(property, item.slug, item.version);
    },
    onSuccess: onClose,
    onError: (error) => {
      setProblem(problemOf(error));
      setConfirming(false);
    },
  });

  const fields = problem?.fields ?? new Map<string, string>();
  const using = item ? goalsUsing(goals, item.slug) : [];
  const busy = save.isPending || archive.isPending;

  const submit = (): void => {
    setProblem(undefined);
    if (name.trim() === '') {
      setLocal('Add a name.');
      return;
    }
    if (!editing && slug === '') {
      setLocal('Add a slug.');
      return;
    }
    setLocal(undefined);
    save.mutate();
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
          {editing ? (writable ? 'Edit event' : item.name) : 'New event'}
        </DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          {editing
            ? `Virtual event ${item.slug}. Counted from autocaptured data; no tag manager.`
            : 'A named event over autocaptured clicks or form submits.'}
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
        {problem?.inUse ? (
          <p role="alert" className="rounded-sm bg-sunken px-2.5 py-1.5 text-sm">
            {using.length > 0
              ? `Used by ${using.map((g) => g.name).join(', ')}. Change or archive those goals first.`
              : 'A goal still uses this event. Change or archive it first.'}
          </p>
        ) : null}
        <Field label="Name" id={`${id}-name`} error={firstError(fields, '/name') ?? local}>
          <Input
            id={`${id}-name`}
            value={name}
            disabled={!writable}
            aria-invalid={fields.has('/name') || undefined}
            placeholder="Pricing billing toggle"
            onChange={(e) => {
              setName(e.target.value);
              if (!editing && !slugTouched) setSlug(slugOf(e.target.value));
            }}
          />
        </Field>
        <Field label="Slug" id={`${id}-slug`} error={firstError(fields, '/slug')}>
          <Input
            id={`${id}-slug`}
            className="font-mono"
            value={slug}
            readOnly={editing}
            disabled={!writable && !editing}
            aria-invalid={fields.has('/slug') || undefined}
            placeholder="pricing_billing_toggle"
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
        <Field label="Event type" id={`${id}-event`} error={firstError(fields, '/event')}>
          <Choice
            label="Event type"
            value={event}
            options={EVENT_TYPES}
            disabled={!writable}
            invalid={fields.has('/event')}
            onChange={setEvent}
          />
        </Field>
        <RulesEditor rules={rules} onChange={setRules} errors={fields} disabled={!writable} />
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
                Archive event
              </Button>
            ) : null}
            <Button type="button" onClick={onClose}>
              {writable ? 'Cancel' : 'Close'}
            </Button>
            {writable ? (
              <Button type="submit" variant="primary" disabled={busy}>
                {editing ? 'Save' : 'Create event'}
              </Button>
            ) : null}
          </>
        )}
      </DialogFooter>
    </form>
  );
}

/** `slug` is the edited event (absent: a new one); the form restarts when the version changes. */
export function VirtualEventDialog({
  open,
  property,
  slug,
  events,
  goals,
  writable,
  onClose,
}: {
  open: boolean;
  property: string;
  slug: string | undefined;
  events: readonly VirtualEvent[];
  goals: readonly Goal[];
  writable: boolean;
  onClose: () => void;
}) {
  const item = slug === undefined ? undefined : events.find((e) => e.slug === slug);
  const [nonce, setNonce] = useState(0);
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <VirtualEventForm
          key={`${slug ?? 'new'}:${String(nonce)}`}
          property={property}
          item={item}
          goals={goals}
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
