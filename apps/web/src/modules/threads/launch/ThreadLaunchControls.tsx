import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useEffect } from 'react';
import { usePluginEnabled, type LaunchControlsProps, type LaunchPill } from '@/shell/sdk';
import { optionsQuery } from '../api';
import { MachineChip, ModelChip, NewPermissionChip } from '../new-thread/chips';
import type { HomeBox } from '../new-thread/draft';
import type { ThreadOptions } from '../types';
import { LaunchNotice } from './LaunchNotice';
import { useThreadLaunch, type LaunchChip } from './use-thread-launch';

/** The chips Home shows (plan E16). */
const CHIPS: readonly LaunchChip[] = ['model', 'machine', 'permission'];

/** The box's pills as a thread's `task` (the first task, with Tasks on) and `context` (the rest). */
export function boxOf(text: string, pills: readonly LaunchPill[], tasksOn: boolean): HomeBox {
  const first = tasksOn ? pills.find((p) => p.kind === 'task') : undefined;
  return {
    text,
    task: first ? { ref: first.ref, title: first.title } : null,
    context: pills.filter((p) => p !== first).map((p) => p.ref),
  };
}

function Controls({
  options,
  text,
  pills,
  setSubmit,
  setNotice,
}: LaunchControlsProps & { options: ThreadOptions }) {
  const navigate = useNavigate();
  const tasksOn = usePluginEnabled('tasks');
  const launch = useThreadLaunch({
    options,
    box: boxOf(text, pills, tasksOn),
    chips: CHIPS,
    onStarted: (thread) => {
      void navigate({ to: '/threads/$key', params: { key: thread.key }, search: {} } as never);
    },
  });
  const { ready, pending, send, failure, note, openInThreads } = launch;
  useEffect(() => {
    setSubmit({ ready, pending, send });
  }, [ready, pending, send, setSubmit]);
  useEffect(
    () => () => {
      setSubmit(null);
      setNotice(null);
    },
    [setSubmit, setNotice],
  );
  useEffect(() => {
    setNotice(
      failure || note ? (
        <LaunchNotice failure={failure} note={note} onOpenInThreads={openInThreads} />
      ) : null,
    );
  }, [failure, note, openInThreads, setNotice]);

  const chip = (target: LaunchChip) => ({
    ...launch.chip(target),
    side: 'bottom' as const,
    popupClassName: 'lp-pop',
  });
  return (
    <div className="lp-cfg -mx-2 -mb-1 flex min-w-0 flex-wrap items-center gap-0.5 border-t border-line px-2 pt-2">
      <fieldset disabled={pending} className="contents">
        <ModelChip {...chip('model')} />
        <MachineChip
          {...chip('machine')}
          compact
          open={launch.machineOpen}
          onOpenChange={launch.setMachineOpen}
        />
        <span className="spacer flex-1 max-[767px]:hidden" />
        <NewPermissionChip {...chip('permission')} />
      </fieldset>
    </div>
  );
}

/**
 * Home's *Start a thread* mode (plan E16; mockup `lpBox` with `lpCfg`): the Model, Machine and
 * Permission chips over Home-local picks seeded from the Threads composer's sticky ones, and a send
 * that builds its own request from them and the box (`homeBody`): the message, the first task pill
 * as `task`, the other pills as `context`, and nothing Home does not show. After a send only the
 * sticky picks are written back to the composer's draft, then the thread opens.
 */
export default function ThreadLaunchControls(props: LaunchControlsProps) {
  // The mode is offered only once the options have loaded (`useLaunchAvailability`).
  const options = useQuery(optionsQuery());
  return options.data ? <Controls {...props} options={options.data} /> : null;
}
