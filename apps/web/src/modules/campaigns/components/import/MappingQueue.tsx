import { toApiError } from '@wrapt/api-client/query';
import { Button, Pill, SegmentedControl, type SegmentedOption } from '@wrapt/ui';
import { useMutation, useQueries } from '@tanstack/react-query';
import { useState } from 'react';
import { EntityChip } from '@/shell/sdk';
import { createCampaign, importObjectsQuery, isProposed, patchImportObject } from '../../api';
import {
  ambiguousText,
  IMPORT_REFRESH_MS,
  mappingHow,
  OBJECT_FILTER_LABEL,
  OBJECT_FILTERS,
  objectKindLabel,
  suggestionChip,
  type ObjectFilter,
} from '../../import-model';
import { formatMoney } from '../../model';
import type { AdAccount, AdObject, Campaign, CreateCampaign, Proposed } from '../../types';
import { actionErrorText } from '../action-error';
import { TablePanel, TD, TH } from '../ListParts';
import { dayText } from './import-format';
import { IgnoreDialog } from './IgnoreDialog';
import { MapDialog } from './MapDialog';

const DAY_MS = 86_400_000;
const NEW_DRAFT_DAYS = 30;

/** The draft's name: the object's, with the pipes of ad naming turned into colons. */
export const draftName = (name: string): string => name.replace(/ \| /g, ': ');

/** The body of the draft made from an object: its name, the days seen as the start, a channel. */
export function draftBody(
  object: Pick<AdObject, 'name' | 'first_seen_at'>,
  platformTitle: string,
  now: Date = new Date(),
): CreateCampaign {
  return {
    name: draftName(object.name),
    type: 'paid_ads',
    start: object.first_seen_at.slice(0, 10),
    end: new Date(now.getTime() + NEW_DRAFT_DAYS * DAY_MS).toISOString().slice(0, 10),
    channels: [platformTitle.toLowerCase()],
  };
}

function CampaignCell({ object }: { object: AdObject }) {
  const suggestion = suggestionChip(object);
  if (object.state === 'mapped' && object.campaign !== null) {
    return (
      <>
        <EntityChip refId={object.campaign} />{' '}
        <span className="text-[11.5px] text-fg-3">{mappingHow(object.how)}</span>
      </>
    );
  }
  if (object.state === 'ignored') {
    return <span className="text-fg-3">Ignored: {object.ignore_reason ?? ''}</span>;
  }
  if (suggestion !== null) {
    return (
      <>
        <span
          className="inline-flex items-center gap-1 rounded-md border border-line-2 px-1.5 py-px text-sm"
          title="A suggestion only: nothing is mapped until you confirm"
        >
          {suggestion.text}
        </span>
        <div className="text-[11.5px] text-fg-3">{suggestion.reason}</div>
      </>
    );
  }
  if (object.state === 'ambiguous') {
    return (
      <>
        <Pill variant="idle">Ambiguous</Pill>
        <div className="text-[11.5px] text-fg-3">{ambiguousText(object)}</div>
      </>
    );
  }
  return <span className="text-fg-3">No match</span>;
}

/**
 * The mapping queue (mockup `cpAdQueue`): the filter (Queue, Mapped, Ignored, All) with the counts
 * of the lists already read, and a table of the ad campaigns and ad sets with their spend of the
 * last 30 days, the days seen, the campaign (or the suggestion, or why there is none) and the
 * actions. Map and Ignore open dialogs; Create draft makes the campaign and then maps to it.
 */
export function MappingQueue({
  accounts,
  platformName,
}: {
  accounts: readonly AdAccount[];
  platformName: (platform: string) => string;
}) {
  const [filter, setFilter] = useState<ObjectFilter>('queue');
  // A list is read when its filter is first chosen; the counts are those of the lists read so far.
  const [visited, setVisited] = useState<readonly ObjectFilter[]>(['queue']);
  const reads = useQueries({
    queries: OBJECT_FILTERS.map((state) => ({
      ...importObjectsQuery({ state }),
      enabled: visited.includes(state),
      refetchInterval: IMPORT_REFRESH_MS,
      refetchIntervalInBackground: false,
    })),
  });
  const [mapping, setMapping] = useState<AdObject>();
  const [ignoring, setIgnoring] = useState<AdObject>();
  const [notice, setNotice] = useState<string>();
  const [problem, setProblem] = useState<string>();

  const read = reads[OBJECT_FILTERS.indexOf(filter)];
  const objects = read?.data?.items ?? [];
  const accountOf = (object: AdObject): AdAccount | undefined =>
    accounts.find((a) => a.id === object.account_id);

  const options: SegmentedOption<ObjectFilter>[] = OBJECT_FILTERS.map((value) => {
    const count = reads[OBJECT_FILTERS.indexOf(value)]?.data?.items.length;
    return {
      value,
      label:
        count === undefined
          ? OBJECT_FILTER_LABEL[value]
          : `${OBJECT_FILTER_LABEL[value]} ${String(count)}`,
    };
  });

  const clear = (): void => {
    setNotice(undefined);
    setProblem(undefined);
  };

  const takeBack = useMutation({
    mutationFn: (object: AdObject) => patchImportObject(object.id, { ignored: false }),
    onMutate: clear,
    onSuccess: (_, object) => {
      setNotice(`Took back “${object.name}” into the queue`);
    },
    onError: (error) => {
      setProblem(actionErrorText(error));
    },
  });

  const draft = useMutation({
    mutationFn: async (object: AdObject) => {
      const platform = platformName(object.platform);
      let created: Campaign | Proposed;
      try {
        created = await createCampaign(draftBody(object, platform));
      } catch (error) {
        throw new Error(`Could not create the draft campaign. ${actionErrorText(error)}`, {
          cause: error,
        });
      }
      if (isProposed(created)) {
        throw new Error(
          'The draft campaign was proposed for review instead of created. Map the ad campaign once it exists.',
        );
      }
      try {
        await patchImportObject(object.id, { campaign: created.key });
      } catch (error) {
        throw new Error(
          `The draft ${created.key} was created, but mapping “${object.name}” to it failed. ${actionErrorText(error)} Map it to ${created.key} yourself.`,
          { cause: error },
        );
      }
      return created;
    },
    onMutate: clear,
    onSuccess: (created, object) => {
      setNotice(
        `Created the draft ${created.key} “${created.name}” and mapped “${object.name}” to it. The days already imported now belong to it`,
      );
    },
    onError: (error) => {
      setProblem(error instanceof Error ? error.message : actionErrorText(error));
    },
  });

  const working = takeBack.isPending || draft.isPending;

  return (
    <section aria-labelledby="import-queue-h" className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <h3 id="import-queue-h" className="text-[13px] font-semibold">
          Mapping queue
        </h3>
        <span className="flex-1" />
        <SegmentedControl
          label="Show"
          options={options}
          value={filter}
          onValueChange={(next) => {
            setFilter(next);
            setVisited((seen) => (seen.includes(next) ? seen : [...seen, next]));
          }}
        />
      </div>
      <p className="text-[12.5px] text-fg-3">
        An ad campaign is mapped by a person, else by{' '}
        <span className="font-mono">utm_campaign</span> equal to a campaign slug, else it waits
        here. Names are never matched by similarity. Mapping attaches the days already imported.
      </p>
      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
      {notice ? (
        <p role="status" className="text-[12.5px] text-fg-2">
          {notice}
        </p>
      ) : null}
      {read?.isError === true ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          Could not load the list. {toApiError(read.error).message}
        </p>
      ) : null}
      <TablePanel>
        <table aria-label="Mapping queue" className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Ad campaign or ad set</th>
              <th className={`${TH} text-right`}>Spend, 30 days</th>
              <th className={TH}>Days seen</th>
              <th className={TH}>Campaign</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {read?.isPending === true ? (
              <tr>
                <td colSpan={5} className="px-2.5 py-3 text-center text-fg-3">
                  Loading…
                </td>
              </tr>
            ) : objects.length === 0 ? (
              <tr>
                <td colSpan={5} className="px-2.5 py-3 text-center text-fg-3">
                  {filter === 'queue'
                    ? 'Nothing is waiting. Every imported ad campaign is mapped or ignored.'
                    : 'Nothing here.'}
                </td>
              </tr>
            ) : (
              objects.map((object) => {
                const waiting = object.state === 'unmapped' || object.state === 'ambiguous';
                const account = accountOf(object);
                return (
                  <tr key={object.id} className="group/row">
                    <td className={TD}>
                      {object.name}
                      <div className="text-[11.5px] text-fg-3">
                        {objectKindLabel(object)} · {platformName(object.platform)}
                        {account === undefined ? '' : ` · ${account.name}`}
                      </div>
                    </td>
                    <td className={`${TD} text-right whitespace-nowrap tabular-nums`}>
                      {object.spend_30d === null ? (
                        <span className="text-fg-3">–</span>
                      ) : (
                        formatMoney(object.spend_30d)
                      )}
                    </td>
                    <td className={`${TD} whitespace-nowrap`}>
                      {dayText(object.first_seen_at)} → {dayText(object.last_seen_at)}
                    </td>
                    <td className={TD}>
                      <CampaignCell object={object} />
                    </td>
                    <td className={`${TD} text-right whitespace-nowrap`}>
                      <span className="inline-flex items-center gap-1.5">
                        {waiting ? (
                          <>
                            <Button
                              size="sm"
                              onClick={() => {
                                clear();
                                setMapping(object);
                              }}
                            >
                              Map…
                            </Button>
                            <Button
                              size="sm"
                              disabled={working}
                              onClick={() => {
                                draft.mutate(object);
                              }}
                            >
                              Create draft
                            </Button>
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={() => {
                                clear();
                                setIgnoring(object);
                              }}
                            >
                              Ignore
                            </Button>
                          </>
                        ) : object.state === 'ignored' ? (
                          <Button
                            size="sm"
                            disabled={working}
                            onClick={() => {
                              takeBack.mutate(object);
                            }}
                          >
                            Take back
                          </Button>
                        ) : (
                          <Button
                            size="sm"
                            onClick={() => {
                              clear();
                              setMapping(object);
                            }}
                          >
                            Remap…
                          </Button>
                        )}
                      </span>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </TablePanel>
      {read?.data?.truncated === true ? (
        <p className="text-[12.5px] text-fg-3">
          Only the first rows are shown. Map or ignore some to see the rest.
        </p>
      ) : null}
      {mapping ? (
        <MapDialog
          key={mapping.id}
          object={mapping}
          onClose={() => {
            setMapping(undefined);
          }}
          onMapped={(campaign) => {
            setNotice(
              `Mapped “${mapping.name}” to ${campaign}. The days already imported now belong to it`,
            );
            setMapping(undefined);
          }}
        />
      ) : null}
      {ignoring ? (
        <IgnoreDialog
          key={ignoring.id}
          object={ignoring}
          onClose={() => {
            setIgnoring(undefined);
          }}
          onIgnored={() => {
            setNotice(`Ignored “${ignoring.name}”`);
            setIgnoring(undefined);
          }}
        />
      ) : null}
    </section>
  );
}
