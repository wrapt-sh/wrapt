import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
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
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { notify, usePerson } from '@/shell/sdk';
import {
  companyMergePreviewQuery,
  companyRowsQuery,
  mergeCompany,
  mergePerson,
  personMergePreviewQuery,
  personRowsQuery,
} from '../api';
import type { MergeFieldDiff, MergeMoves, MergePreview, MergeSide } from '../types';

/** A company or a person by name; keys are only ever secondary text. */
export interface MergeRef {
  key: string;
  name: string;
}

export type MergeKind = 'company' | 'person';

const WORDS: Record<MergeKind, string> = { company: 'company', person: 'person' };

/** The 409 `reason` codes in words; a code is never shown. */
const REASONS: Record<string, string> = {
  already_merged: 'One of these records was already merged. Close this and open the current one.',
  acl_mismatch: 'These records are visible to different people, so they cannot be merged.',
  erased: 'One of these records was erased and cannot be merged.',
  deleted: 'One of these records was deleted and cannot be merged.',
};

/** What went wrong with a merge, in words. */
export function mergeProblem(error: unknown): string {
  const api = toApiError(error);
  const reason = api.problem?.reason;
  if (reason !== undefined && REASONS[reason] !== undefined) return REASONS[reason];
  if (api.status === 403) return 'Only admins can merge records.';
  if (api.status === 412)
    return 'The record changed while you were reviewing. Close this and try again.';
  if (api.status === 422) return 'Those choices could not be applied. Check them and try again.';
  return 'Could not merge. Try again.';
}

const plural = (n: number, one: string, many = `${one}s`): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/** "1 domain, 2 contacts, 14 timeline items": what a merge moves, without the zeros. */
export function movesLine(moves: MergeMoves): string {
  const parts = [
    moves.domains ? plural(moves.domains, 'domain') : '',
    moves.contacts ? plural(moves.contacts, 'contact') : '',
    moves.deals ? plural(moves.deals, 'deal') : '',
    moves.accounts ? plural(moves.accounts, 'product account') : '',
    moves.emails ? plural(moves.emails, 'email') : '',
    moves.affiliations ? plural(moves.affiliations, 'company link') : '',
    moves.timeline_items ? plural(moves.timeline_items, 'timeline item') : '',
  ].filter((part) => part !== '');
  return parts.length === 0 ? 'Nothing else moves' : parts.join(', ');
}

/** `.opt` of the mockup: a bordered choice that lights up when checked. */
function Option({
  name,
  checked,
  onSelect,
  children,
}: {
  name: string;
  checked: boolean;
  onSelect: () => void;
  children: React.ReactNode;
}) {
  return (
    <label className="flex min-w-0 cursor-default flex-col gap-[3px] rounded-lg border border-line-2 px-3 py-2.5 text-left hover:border-fg-3 has-checked:border-accent has-checked:bg-accent-soft has-checked:shadow-[0_0_0_1px_var(--accent)] has-focus-visible:[box-shadow:var(--ring-focus)]">
      <input type="radio" name={name} checked={checked} onChange={onSelect} className="sr-only" />
      {children}
    </label>
  );
}

function OwnerName({ id }: { id: string }) {
  const { person, isLoading } = usePerson(id);
  return <>{person?.display_name ?? (isLoading ? 'Loading name' : 'Unknown person')}</>;
}

/** A field value in words; an owner is a person's name, never an id. */
function ValueText({ field, value }: { field: string; value: unknown }) {
  if (
    value === null ||
    value === undefined ||
    value === '' ||
    (Array.isArray(value) && !value.length)
  )
    return <span className="text-md text-fg-3">Not set</span>;
  let text: React.ReactNode;
  if (field === 'owner_id' && typeof value === 'string') text = <OwnerName id={value} />;
  else if (typeof value === 'boolean') text = value ? 'Yes' : 'No';
  else if (Array.isArray(value)) text = value.map(String).join(', ');
  else if (typeof value === 'string' || typeof value === 'number') text = String(value);
  else text = JSON.stringify(value);
  return <span className="min-w-0 text-md break-words">{text}</span>;
}

function FieldRow({
  row,
  side,
  onChange,
}: {
  row: MergeFieldDiff;
  side: MergeSide;
  onChange: (side: MergeSide) => void;
}) {
  return (
    <div role="radiogroup" aria-label={row.label} className="flex flex-col gap-1.5">
      <span aria-hidden className="text-sm font-medium text-fg-2">
        {row.label}
      </span>
      <div className="grid grid-cols-2 gap-2">
        {(['loser', 'survivor'] as const).map((which) => (
          <Option
            key={which}
            name={`merge-${row.key}`}
            checked={side === which}
            onSelect={() => {
              onChange(which);
            }}
          >
            <ValueText
              field={row.key}
              value={which === 'loser' ? row.loser_value : row.survivor_value}
            />
          </Option>
        ))}
      </div>
    </div>
  );
}

function Pick({
  kind,
  from,
  onPick,
  onClose,
}: {
  kind: MergeKind;
  from: MergeRef;
  onPick: (survivor: MergeRef) => void;
  onClose: () => void;
}) {
  const [text, setText] = useState('');
  const companies = useQuery({
    ...companyRowsQuery({ q: text.trim(), limit: 20 }),
    enabled: kind === 'company',
  });
  const people = useQuery({
    ...personRowsQuery({ q: text.trim(), limit: 20 }),
    enabled: kind === 'person',
  });
  const query = kind === 'company' ? companies : people;
  const rows: { key: string; name: string; detail: string | null }[] =
    kind === 'company'
      ? (companies.data?.items ?? []).map((c) => ({
          key: c.key,
          name: c.name,
          detail: c.primary_domain ?? null,
        }))
      : (people.data?.items ?? []).map((p) => ({
          key: p.key,
          name: p.full_name ?? 'Unnamed contact',
          detail:
            p.title && p.company
              ? `${p.title} at ${p.company.name}`
              : (p.company?.name ?? p.title ?? null),
        }));
  const shown = rows.filter((r) => r.key !== from.key);
  return (
    <>
      <DialogHeader className="shrink-0">
        <DialogTitle className="text-[16px]">{`Merge ${from.name} into…`}</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          Pick the {WORDS[kind]} that stays. {from.name} is merged into it, and the old link opens
          the one you pick.
        </DialogDescription>
      </DialogHeader>
      <DialogBody className="min-h-0 flex-1 overflow-y-auto">
        <Input
          aria-label={`Find ${WORDS[kind]}`}
          placeholder={kind === 'company' ? 'Search companies…' : 'Search people…'}
          value={text}
          onChange={(e) => {
            setText(e.target.value);
          }}
        />
        <div
          role="group"
          aria-label={kind === 'company' ? 'Matching companies' : 'Matching people'}
          className="flex max-h-60 flex-col gap-1 overflow-y-auto"
        >
          {shown.map((r) => (
            <Button
              key={r.key}
              variant="ghost"
              className="flex h-auto w-full items-center justify-start gap-2 py-1.5 text-left"
              onClick={() => {
                onPick({ key: r.key, name: r.name });
              }}
            >
              <span className="min-w-0 flex-1 truncate font-medium">{r.name}</span>
              {r.detail ? <span className="truncate text-sm text-fg-3">{r.detail}</span> : null}
              <span className="font-mono text-[11.5px] text-fg-3">{r.key}</span>
            </Button>
          ))}
        </div>
        {query.isPending ? (
          <p role="status" className="text-sm text-fg-2">
            {kind === 'company' ? 'Finding companies…' : 'Finding people…'}
          </p>
        ) : null}
        {query.isError ? (
          <p role="alert" className="text-sm text-bad-ink">
            {kind === 'company' ? 'Could not load companies.' : 'Could not load people.'}
          </p>
        ) : null}
        {query.isSuccess && shown.length === 0 ? (
          <p role="status" className="text-sm text-fg-2">
            {kind === 'company' ? 'No matching companies' : 'No matching people'}
          </p>
        ) : null}
      </DialogBody>
      <DialogFooter className="shrink-0">
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
      </DialogFooter>
    </>
  );
}

function Review({
  kind,
  from,
  survivor,
  onBack,
  onClose,
  onMerged,
}: {
  kind: MergeKind;
  from: MergeRef;
  survivor: MergeRef;
  onBack: () => void;
  onClose: () => void;
  onMerged: (survivor: MergeRef) => void;
}) {
  const company = useQuery({
    ...companyMergePreviewQuery(from.key, survivor.key),
    enabled: kind === 'company',
  });
  const person = useQuery({
    ...personMergePreviewQuery(from.key, survivor.key),
    enabled: kind === 'person',
  });
  const preview = kind === 'company' ? company : person;
  const data: MergePreview | undefined = preview.data;
  const [fields, setFields] = useState<Record<string, MergeSide>>({});
  const [deals, setDeals] = useState<Record<string, string>>({});
  const [problem, setProblem] = useState<string>();
  const requestKey = useRef(newIdempotencyKey());
  const sentBody = useRef<string | undefined>(undefined);

  const side = (row: MergeFieldDiff): MergeSide => fields[row.key] ?? row.default;
  const merge = useMutation({
    mutationFn: () => {
      if (!data) return Promise.reject(new Error('no preview'));
      const chosen = Object.fromEntries(data.fields.map((row) => [row.key, side(row)]));
      const body = {
        into: survivor.key,
        ...(data.fields.length ? { fields: chosen } : {}),
        ...(kind === 'company' && data.deal_conflicts.length
          ? {
              deal_survivors: data.deal_conflicts.map((c) => ({
                pipeline: c.pipeline,
                deal: deals[c.pipeline] ?? c.survivor_deal.key,
              })),
            }
          : {}),
      };
      const text = JSON.stringify(body);
      if (sentBody.current !== text) {
        requestKey.current = newIdempotencyKey();
        sentBody.current = text;
      }
      return kind === 'company'
        ? mergeCompany(from.key, body, requestKey.current).then((c): MergeRef => ({
            key: c.key,
            name: c.name,
          }))
        : mergePerson(from.key, body, requestKey.current).then((p): MergeRef => ({
            key: p.key,
            name: p.full_name ?? survivor.name,
          }));
    },
    onSuccess: (result) => {
      const name = result.name;
      onClose();
      notify({ title: `Merged into ${name}` });
      onMerged({ key: result.key, name });
    },
    onError: (error) => {
      setProblem(mergeProblem(error));
    },
  });

  const blocked = data?.blocked ?? undefined;
  return (
    <>
      <DialogHeader className="shrink-0">
        <DialogTitle className="text-[16px]">{`Merge ${from.name} into ${survivor.name}`}</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          {`${from.name} will be merged into ${survivor.name}. The old link will open ${survivor.name}.`}
        </DialogDescription>
      </DialogHeader>
      <DialogBody className="min-h-0 flex-1 overflow-y-auto">
        {preview.isPending ? (
          <p role="status" className="text-sm text-fg-2">
            Checking what would change…
          </p>
        ) : null}
        {preview.isError ? (
          <p role="alert" className="text-sm text-bad-ink">
            {mergeProblem(preview.error)}
          </p>
        ) : null}
        {blocked ? (
          <p role="alert" className="text-sm text-bad-ink">
            {blocked.message}
          </p>
        ) : null}
        {data && !blocked ? (
          <>
            {data.fields.length > 0 ? (
              <p className="text-sm text-fg-3">Choose the value to keep where the two differ.</p>
            ) : null}
            {data.fields.map((row) => (
              <FieldRow
                key={row.key}
                row={row}
                side={side(row)}
                onChange={(next) => {
                  setFields((prev) => ({ ...prev, [row.key]: next }));
                }}
              />
            ))}
            {data.deal_conflicts.map((c) => (
              <div
                key={c.pipeline}
                role="radiogroup"
                aria-label="Open deal"
                className="flex flex-col gap-1.5"
              >
                <span aria-hidden className="text-sm font-medium text-fg-2">
                  Open deal
                </span>
                <p className="text-sm text-fg-3">
                  Both have an open deal. The one you do not keep is merged into the other.
                </p>
                <div className="grid grid-cols-2 gap-2">
                  {[
                    { deal: c.loser_deal, name: data.from.name },
                    { deal: c.survivor_deal, name: data.into.name },
                  ].map(({ deal, name }) => (
                    <Option
                      key={deal.key}
                      name={`merge-deal-${c.pipeline}`}
                      checked={(deals[c.pipeline] ?? c.survivor_deal.key) === deal.key}
                      onSelect={() => {
                        setDeals((prev) => ({ ...prev, [c.pipeline]: deal.key }));
                      }}
                    >
                      <b className="text-md font-semibold">{name}</b>
                      <span className="text-sm text-fg-2">{deal.stage_name}</span>
                    </Option>
                  ))}
                </div>
              </div>
            ))}
            <p className="text-sm text-fg-2">{`What moves: ${movesLine(data.moves)}`}</p>
          </>
        ) : null}
        {problem ? (
          <p role="alert" className="text-sm text-bad-ink">
            {problem}
          </p>
        ) : null}
      </DialogBody>
      <DialogFooter className="shrink-0">
        <Button type="button" variant="ghost" onClick={onBack}>
          Back
        </Button>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        {data && !blocked ? (
          <Button
            type="button"
            variant="primary"
            disabled={merge.isPending}
            onClick={() => {
              setProblem(undefined);
              merge.mutate();
            }}
          >
            Merge
          </Button>
        ) : null}
      </DialogFooter>
    </>
  );
}

/**
 * Merge this company or person (the loser) into another (CC6 D22). Step 1 picks the survivor by
 * name; step 2 shows what differs, with the preview's defaults, and what moves. Admin only; the
 * caller shows the menu only to admins. `onMerged` navigates to the survivor.
 */
export function MergeDialog({
  kind,
  from,
  onClose,
  onMerged,
}: {
  kind: MergeKind;
  from: MergeRef;
  onClose: () => void;
  onMerged: (survivor: MergeRef) => void;
}) {
  const [survivor, setSurvivor] = useState<MergeRef | null>(null);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent className="overflow-hidden @min-[600px]:max-h-[calc(100dvh-48px)]">
        {survivor ? (
          <Review
            kind={kind}
            from={from}
            survivor={survivor}
            onBack={() => {
              setSurvivor(null);
            }}
            onClose={onClose}
            onMerged={onMerged}
          />
        ) : (
          <Pick kind={kind} from={from} onPick={setSurvivor} onClose={onClose} />
        )}
      </DialogContent>
    </Dialog>
  );
}
