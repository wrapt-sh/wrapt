import { useQuery } from '@tanstack/react-query';
import { useShellServices } from '@/shell/services';
import { purgePreviewQuery, type PurgePreview } from './api';
import { Note } from './marketplace-ui';

const n = (value: number): string => value.toLocaleString('en-US');
const people = (value: number): string => `${n(value)} ${value === 1 ? 'person' : 'people'}`;
const orgs = (value: number): string =>
  `${n(value)} ${value === 1 ? 'organization' : 'organizations'}`;

/** What stays after a purge, in words ("12 people and 3 organizations stay ... : Meetings (25)"). */
export function countsSentence(d: NonNullable<PurgePreview['directory']>): string {
  const deleted = `${people(d.people_deleted)} and ${orgs(d.organizations_deleted)} are deleted.`;
  const kept = [
    d.people_kept > 0 ? people(d.people_kept) : '',
    d.organizations_kept > 0 ? orgs(d.organizations_kept) : '',
  ].filter((part) => part !== '');
  if (kept.length === 0) return deleted;
  const by = d.kept_by.map((k) => `${k.name} (${n(k.people + k.organizations)})`).join(', ');
  const verb = d.people_kept + d.organizations_kept === 1 ? 'stays' : 'stay';
  return `${deleted} ${kept.join(' and ')} ${verb} because other plugins know them: ${by}.`;
}

/**
 * The counts at the top of the purge dialog (the mockup's `plgpurge`). Nothing while the read is
 * loading or fails: the purge is never held back by it.
 */
export function PurgeCounts({ plugin }: { plugin: string }) {
  const { api } = useShellServices();
  const query = useQuery({ ...purgePreviewQuery(api, plugin), enabled: plugin !== 'directory' });
  if (plugin === 'directory')
    return (
      <Note>
        <b className="font-medium">What stays after a purge</b>
        <br />
        Erasure records (so erased people are never created again), the reserved P- and C- numbers,
        the audit trail and settings.
      </Note>
    );
  const directory = query.data?.directory;
  if (!directory) return null;
  return <Note>{countsSentence(directory)}</Note>;
}
