import { Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { ViewBarSlot, useProjectSlug } from '@/shell/sdk';
import { useTaskChangeSync } from '../hooks/useTaskChangeSync';
import { callsSubtitle, granolaConnected, recorderSubtitle } from '../format';
import { meetingListQuery, recorderQuery } from '../requests';

export type MeetingsTab = 'calls' | 'actions' | 'recorder';

/** Action items: the mockup's sub line, unchanged. */
const ACTIONS_SUB = 'Every action item from every recorded call';

type Connections = readonly { provider: string; status: string }[] | undefined;

/** The sub line of a sub-tab: the list's count and the connections, the connections, or the fixed text. */
function useSubline(tab: MeetingsTab, connections: Connections): string {
  const project = useProjectSlug();
  const list = useQuery({
    ...meetingListQuery({}, undefined, project),
    enabled: tab === 'calls',
  });
  if (tab === 'actions') return ACTIONS_SUB;
  if (tab === 'recorder') return recorderSubtitle(connections);
  if (list.data === undefined) return '';
  return callsSubtitle(list.data.items.length, list.data.next_cursor !== null, connections);
}

/**
 * The Meetings frame (mockup `vMeetings`): the sub-tabs Calls / Action items / Recorder are the
 * view bar's (the module's `tabs`); this puts the sub line and the header status pill into the end
 * of the bar, as the mockup's `.topbar` does; the pill is on Calls only, as in the mockup. M0 has no
 * recorder bot, so the mockup's "Recording all calendar calls" is the true "Importing from Granola"
 * when Granola is connected and a neutral "Granola not connected" when it is not, a link to the
 * Recorder tab either way (an intentional difference).
 */
export function MeetingsFrame({ tab, children }: { tab: MeetingsTab; children: ReactNode }) {
  const project = useProjectSlug();
  const recorder = useQuery({ ...recorderQuery(project), enabled: tab !== 'actions' });
  const sub = useSubline(tab, recorder.data?.connections);
  const connected = granolaConnected(recorder.data?.connections);
  useTaskChangeSync();
  return (
    <>
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">{sub}</p>
        {tab === 'calls' && recorder.data !== undefined && (
          <Link to="/meetings/recorder" title="Recorder settings" className="max-md:hidden">
            {connected ? (
              <Pill variant="run">Importing from Granola</Pill>
            ) : (
              <Pill>Granola not connected</Pill>
            )}
          </Link>
        )}
      </ViewBarSlot>
      <div className="min-h-0 min-w-0">{children}</div>
    </>
  );
}
