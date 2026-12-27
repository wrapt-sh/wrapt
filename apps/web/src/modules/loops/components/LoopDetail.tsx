import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { fmtWhen, unavailableText } from '../format';
import { useLoopCommands } from '../hooks/useLoopCommands';
import { useLoopList } from '../hooks/useLoopList';
import { useLoopWrites } from '../hooks/useLoopWrites';
import { useRunActivity } from '../hooks/useRunActivity';
import { useRuns } from '../hooks/useRuns';
import { listKeys } from '../list-model';
import { loopActions } from '../permissions';
import { templatesQuery } from '../requests';
import type { LoopEntity } from '../types';
import { NoticeBanner, PauseBanner, UnavailableBanner } from './Banners';
import { InstructionsSection } from './InstructionsSection';
import {
  AccessDialog,
  ConfirmDialog,
  LoopDialog,
  PauseDialog,
  VersionsDialog,
} from './LazyDialogs';
import { LoopFacts } from './LoopFacts';
import { LoopHeader } from './LoopHeader';
import type { LoopMenuAction } from './MoreMenu';
import { ReviewSection } from './ReviewSection';
import { RunHistory } from './RunHistory';
import { Stats } from './Stats';

type Dialog = 'pause' | 'publish' | 'versions' | 'archive' | 'edit' | 'duplicate' | null;

/**
 * One loop's detail pane (mockup `loopDetail()`, D7): header and actions, banners, the 7-day
 * stats, *Waiting for review*, the instructions, the key-value block and the run history.
 */
export function LoopDetail({ entity }: { entity: LoopEntity }) {
  const me = useCurrentUser();
  const key = entity.key;
  const navigate = useNavigate();
  const writes = useLoopWrites(key);
  const runs = useRuns(key);
  useRunActivity(runs.latest, runs.ready);
  const list = useLoopList();
  const [dialog, setDialog] = useState<Dialog>(null);

  const { detail } = entity;
  const def = (detail.draft ?? detail.current)?.definition;
  const templateRef = def?.template ?? undefined;
  const templates = useQuery({ ...templatesQuery(), enabled: templateRef !== undefined });
  const template = templates.data?.items.find((t) => t.id === templateRef?.split('@')[0]);
  const unavailable =
    writes.refusal ?? (template && !template.available ? unavailableText(template) : undefined);

  const actions = loopActions(
    entity,
    { id: me.id, role: me.role },
    { runActive: runs.active, ...(unavailable === undefined ? {} : { unavailable }) },
  );
  const hasDraft = detail.draft !== null && detail.draft !== undefined;
  const draftNumber = entity.draft_version ?? (entity.current_version ?? 0) + 1;
  const publishLabel = `Publish v${String(draftNumber)}`;
  const scheduled = (def?.triggers ?? []).some((t) => t.kind === 'cron' && Boolean(t.cron));
  const nextFire = detail.next_fires[0];
  const empty =
    entity.status === 'draft'
      ? 'No runs yet. Test it, then publish.'
      : scheduled && nextFire
        ? `Next run ${fmtWhen(nextFire)}`
        : 'Runs only when started';

  const close = (): void => {
    setDialog(null);
  };
  const archive = async (): Promise<void> => {
    const keys = listKeys(list.groups);
    const at = keys.indexOf(key);
    const next = keys[at + 1] ?? keys[at - 1];
    const result = await writes.archive();
    close();
    if (result !== 'ok') return;
    if (next === undefined) void navigate({ to: '/loops' });
    else void navigate({ to: '/loops/$key', params: { key: next }, replace: true });
  };
  useLoopCommands(key, actions, {
    runNow: () => void writes.runNow(),
    test: () => void writes.test(hasDraft),
    pause: () => {
      setDialog('pause');
    },
    resume: () => void writes.resume(),
    publish: () => {
      setDialog('publish');
    },
  });
  const onMenu = (action: LoopMenuAction): void => {
    setDialog(action);
  };

  return (
    <section
      aria-label="Loop"
      className="flex max-w-[980px] flex-col gap-5.5 px-7 pt-5.5 pb-10 max-[860px]:px-4 max-[860px]:pt-4.5 max-[860px]:pb-8"
    >
      <LoopHeader
        entity={entity}
        actions={actions}
        publishLabel={publishLabel}
        onRunNow={() => void writes.runNow()}
        onTest={() => void writes.test(hasDraft)}
        onPause={() => {
          setDialog('pause');
        }}
        onResume={() => void writes.resume()}
        onPublish={() => {
          setDialog('publish');
        }}
        onMenu={onMenu}
      />
      {entity.status === 'paused' && <PauseBanner loop={entity} />}
      {unavailable !== undefined && <UnavailableBanner text={unavailable} />}
      {writes.notice && <NoticeBanner notice={writes.notice} onDismiss={writes.dismissNotice} />}
      <Stats stats={detail.stats} />
      <ReviewSection loopKey={key} canDecide={actions.edit.visible} />
      <InstructionsSection
        server={def?.instructions ?? ''}
        editable={actions.edit.visible}
        unpublished={entity.status !== 'draft' && hasDraft && actions.edit.visible}
        publishLabel={publishLabel}
        writes={writes}
        onPublish={() => {
          setDialog('publish');
        }}
      />
      <LoopFacts definition={def} loopClass={entity.class} />
      <RunHistory runs={runs} empty={empty} />
      {dialog === 'pause' && (
        <PauseDialog
          name={entity.name}
          busy={writes.pending}
          onClose={close}
          onConfirm={(reason, cancelRunning) => {
            void writes.pause(reason, cancelRunning).then(close);
          }}
        />
      )}
      {dialog === 'publish' && (
        <AccessDialog
          loopKey={key}
          name={entity.name}
          versionLabel={`v${String(draftNumber)}`}
          firstPublish={entity.status === 'draft'}
          definition={def}
          writes={writes}
          onClose={close}
        />
      )}
      {dialog === 'versions' && <VersionsDialog loopKey={key} name={entity.name} onClose={close} />}
      {dialog === 'archive' && (
        <ConfirmDialog
          title="Archive this loop"
          description={`${entity.name} stops running and leaves the list. Its runs stay readable.`}
          confirm="Archive loop"
          busy={writes.pending}
          onClose={close}
          onConfirm={() => void archive()}
        />
      )}
      {(dialog === 'edit' || dialog === 'duplicate') && (
        <LoopDialog mode={dialog} loop={entity} onClose={close} />
      )}
    </section>
  );
}
