import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { useEntity } from '@/shell/sdk';
import { checklistQuery, resultsQuery } from '../requests';
import { shownSnapshot } from '../results-model';
import type { DecisionOutcome, Experiment } from '../types';
import { Button } from '@wrapt/ui';
import { DecideDialog, ExtendDialog, ManualResultsDialog, StopDialog } from './dialogs';
import { useAbLiveReads } from '../live';
import { DraftPanel } from './DraftPanel';
import { Results } from './Results';
import {
  AlertBanners,
  DecisionBox,
  DetailHead,
  HealthStrip,
  Hypothesis,
  Linked,
  RevenuePanel,
} from './Sections';

type Dialog =
  | { kind: 'decide'; outcome: DecisionOutcome }
  | { kind: 'extend'; mode: 'extend' | 'replan' }
  | { kind: 'stop' }
  | { kind: 'manual' }
  | null;

const SHELL =
  'flex max-w-245 flex-col gap-5.5 px-7 pt-5.5 pb-10 max-[860px]:px-4 max-[860px]:pt-4.5 max-[860px]:pb-8';

function Draft({ e }: { e: Experiment }) {
  // The key carries the version, so every write starts a new query: keep the last checklist on
  // screen meanwhile, or the open editor would be torn down and lose its state.
  const checklist = useQuery({
    ...checklistQuery(e.key, e.version),
    placeholderData: keepPreviousData,
  });
  return (
    <>
      <Hypothesis e={e} />
      <DraftPanel e={e} checklist={checklist.data} />
    </>
  );
}

/** *Stop…* on a running test and *Enter results* on a stopped or manual-mode one (not in the mockup). */
function RunControls({
  e,
  onStop,
  onManual,
}: {
  e: Experiment;
  onStop: () => void;
  onManual: () => void;
}) {
  const stoppable = e.status === 'running';
  const manual =
    (e.status === 'running' || e.status === 'stopped' || e.status === 'decided') &&
    (e.status === 'stopped' || e.results_mode === 'manual');
  if (!stoppable && !manual) return null;
  return (
    <div className="flex flex-wrap items-center gap-2">
      {manual ? <Button onClick={onManual}>Enter results</Button> : null}
      {stoppable ? <Button onClick={onStop}>Stop…</Button> : null}
    </div>
  );
}

function Running({
  e,
  onDecide,
  onExtend,
  onStop,
  onManual,
}: {
  e: Experiment;
  onDecide: (o: DecisionOutcome) => void;
  onExtend: () => void;
  onStop: () => void;
  onManual: () => void;
}) {
  const results = useQuery(resultsQuery(e.key, e.version));
  const data = results.data;
  const snapshot = data ? shownSnapshot(data) : undefined;
  return (
    <>
      {results.isError ? (
        <p role="alert" className="text-bad-ink">
          The results could not be loaded.
        </p>
      ) : null}
      {data ? (
        <>
          <HealthStrip results={data} snapshot={snapshot} />
          <AlertBanners alerts={data.alerts} versionChanged={e.metric_version_changed === true} />
          {snapshot ? (
            <Results e={e} results={data} snapshot={snapshot} />
          ) : (
            <p role="status" className="text-fg-3">
              No results yet. The first snapshot arrives with the next refresh.
            </p>
          )}
        </>
      ) : results.isError ? null : (
        <p role="status" className="text-fg-3">
          Loading the results
        </p>
      )}
      <RevenuePanel />
      <DecisionBox e={e} snapshot={snapshot} onDecide={onDecide} onExtend={onExtend} />
      <RunControls e={e} onStop={onStop} onManual={onManual} />
      <Hypothesis e={e} />
    </>
  );
}

/**
 * The detail pane (mockup `expDetail`, PRD-08 §6): the header, then for a draft the launch
 * checklist, for everything else the health strip, results, revenue panel and decision box;
 * hypothesis and links last. Names, never ids.
 */
export function AbDetail({ refKey }: { refKey: string }) {
  const entity = useEntity(refKey);
  useAbLiveReads(refKey);
  const [dialog, setDialog] = useState<Dialog>(null);
  if (entity.isError) {
    return (
      <div className={SHELL}>
        <p role="alert" className="text-bad-ink">
          This test does not exist, or you cannot see it.
        </p>
      </div>
    );
  }
  // A cached list row is a placeholder: it has no variants or metrics yet.
  if (!entity.data || entity.isPlaceholderData) {
    return (
      <div
        role="status"
        aria-label="Loading the test"
        className="m-6 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
      />
    );
  }
  const e = entity.data as unknown as Experiment;
  const closeDialog = (): void => {
    setDialog(null);
  };
  const planning = e.status === 'draft' || e.status === 'review';
  return (
    <div className={SHELL} data-ab-detail={e.key}>
      <DetailHead e={e} />
      {planning ? (
        <Draft e={e} />
      ) : (
        <Running
          e={e}
          onDecide={(outcome) => {
            setDialog({ kind: 'decide', outcome });
          }}
          onExtend={() => {
            setDialog({ kind: 'extend', mode: 'extend' });
          }}
          onStop={() => {
            setDialog({ kind: 'stop' });
          }}
          onManual={() => {
            setDialog({ kind: 'manual' });
          }}
        />
      )}
      <Linked e={e} />
      {dialog?.kind === 'decide' ? (
        <DecideDialog
          experiment={e}
          outcome={dialog.outcome}
          onClose={() => {
            setDialog(null);
          }}
        />
      ) : null}
      {dialog?.kind === 'stop' ? <StopDialog experiment={e} onClose={closeDialog} /> : null}
      {dialog?.kind === 'manual' ? (
        <ManualResultsDialog experiment={e} onClose={closeDialog} />
      ) : null}
      {dialog?.kind === 'extend' ? (
        <ExtendDialog
          experiment={e}
          mode={dialog.mode}
          onClose={() => {
            setDialog(null);
          }}
        />
      ) : null}
    </div>
  );
}
