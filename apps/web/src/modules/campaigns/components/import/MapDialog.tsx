import { useMutation } from '@tanstack/react-query';
import { Button } from '@wrapt/ui';
import { useEffect, useId, useState } from 'react';
import { campaignListQuery, patchImportObject } from '../../api';
import { usePagedList } from '../../hooks/usePagedList';
import { suggestionChip } from '../../import-model';
import { filtersToQuery } from '../../model';
import { CAMPAIGN_STATUSES, type AdObject } from '../../types';
import { actionErrorText } from '../action-error';
import { LifecycleDialog } from '../LifecycleDialog';
import { SELECT_CLASS } from '../ListControls';
import { Field } from '../NewCampaignDialog';

/** The campaigns a person can map to: every status but `closed` (an import never changes one). */
const OPEN_STATUSES = CAMPAIGN_STATUSES.filter((s) => s !== 'closed');
const PAGE_SIZE = 25;

/** The text after `ms` of stillness, so a search request waits for the typing to pause. */
function useDebounced(value: string, ms: number): string {
  const [out, setOut] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setOut(value);
    }, ms);
    return () => {
      clearTimeout(timer);
    };
  }, [value, ms]);
  return out;
}

/**
 * Map or remap an ad campaign or ad set (mockup `MODALS.cpAdMap`): a search over the open
 * campaigns by key or name (the server's `q`, paged with "Load more") and a select of the matches.
 * The chosen campaign is kept apart from the matches, so a suggestion or current campaign beyond
 * the first page, or one a new search no longer lists, stays chosen. A suggestion preselects its
 * campaign but is applied only when the person confirms. The server decides per campaign: its
 * `403` and `409` read in the dialog. Mount it per object (it starts from the object's suggestion
 * or its current campaign).
 */
export function MapDialog({
  object,
  onClose,
  onMapped,
}: {
  object: AdObject;
  onClose: () => void;
  onMapped: (campaign: string) => void;
}) {
  const id = useId();
  const [search, setSearch] = useState('');
  const text = useDebounced(search.trim(), 250);
  const list = usePagedList(
    (cursor) =>
      campaignListQuery({
        q: filtersToQuery({ status: OPEN_STATUSES, text }),
        limit: PAGE_SIZE,
        cursor,
      }),
    text,
  );
  const options = list.pages.flatMap((page) => page.items);
  const suggestion = suggestionChip(object);
  const [choice, setChoice] = useState<{ key: string; name: string | undefined }>();
  const [error, setError] = useState<string>();
  const preset = suggestion?.campaign ?? object.campaign ?? '';
  const wanted = choice?.key ?? preset;
  // The chosen campaign is always an option, listed or not; its name is known once it was listed.
  const listed = options.find((c) => c.key === wanted);
  const name = listed?.name ?? (choice?.key === wanted ? choice.name : undefined);
  const extra = wanted !== '' && listed === undefined ? { key: wanted, name } : undefined;
  const selected = wanted;
  const remap = object.state === 'mapped';

  const map = useMutation({
    mutationFn: (campaign: string) => patchImportObject(object.id, { campaign }),
    onSuccess: (_, campaign) => {
      onMapped(campaign);
    },
    onError: (e) => {
      setError(actionErrorText(e));
    },
  });

  const submit = (): void => {
    setError(undefined);
    if (selected === '') {
      setError('Choose the campaign to map it to.');
      return;
    }
    map.mutate(selected);
  };

  return (
    <LifecycleDialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      title={`${remap ? 'Remap' : 'Map'} “${object.name}”`}
      subtitle={
        object.kind === 'adset'
          ? 'An ad set mapping overrides its campaign, so one ad campaign can feed two campaigns.'
          : 'The days already imported for this ad campaign move to the campaign you choose.'
      }
      submitLabel="Map"
      pending={map.isPending}
      error={error}
      onSubmit={submit}
    >
      <Field label="Search campaigns" id={`${id}-search`}>
        <input
          id={`${id}-search`}
          type="search"
          className={SELECT_CLASS}
          placeholder="Key or name"
          value={search}
          onChange={(event) => {
            setSearch(event.target.value);
          }}
        />
      </Field>
      <Field label="Campaign (key or name)" id={`${id}-campaign`}>
        <select
          id={`${id}-campaign`}
          className={SELECT_CLASS}
          value={selected}
          onChange={(event) => {
            const key = event.target.value;
            setChoice({ key, name: options.find((c) => c.key === key)?.name });
          }}
        >
          <option value="">Choose a campaign…</option>
          {extra === undefined ? null : (
            <option value={extra.key}>
              {extra.name === undefined ? extra.key : `${extra.key} · ${extra.name}`}
            </option>
          )}
          {options.map((c) => (
            <option key={c.key} value={c.key}>
              {c.key} · {c.name}
            </option>
          ))}
        </select>
        {list.isPending ? (
          <span role="status" className="text-[12px] text-fg-3">
            Loading campaigns…
          </span>
        ) : list.isError ? (
          <span role="alert" className="flex items-center gap-2 text-[12px] text-bad-ink">
            Could not load the campaigns.
            <Button
              size="sm"
              onClick={() => {
                void list.refetch();
              }}
            >
              Try again
            </Button>
          </span>
        ) : options.length === 0 ? (
          <span className="text-[12px] text-fg-3">No open campaign matches.</span>
        ) : null}
        {list.moreFailed ? (
          <span role="alert" className="flex items-center gap-2 text-[12px] text-bad-ink">
            Could not load more campaigns.
            <Button
              size="sm"
              onClick={() => {
                void list.retryMore();
              }}
            >
              Try again
            </Button>
          </span>
        ) : list.hasMore ? (
          <Button
            size="sm"
            className="self-start"
            disabled={list.loadingMore}
            onClick={list.loadMore}
          >
            {list.loadingMore ? 'Loading…' : 'Load more'}
          </Button>
        ) : null}
      </Field>
      {suggestion !== null && choice === undefined ? (
        <p className="text-[12.5px] text-fg-3">
          {suggestion.text}: {suggestion.reason}. Confirm it by choosing Map.
        </p>
      ) : null}
      {remap && object.campaign !== null ? (
        <p className="text-[12.5px] text-fg-3">
          Spend moves from {object.campaign}; both campaigns get an activity entry and hand entries
          never move.
        </p>
      ) : null}
    </LifecycleDialog>
  );
}
