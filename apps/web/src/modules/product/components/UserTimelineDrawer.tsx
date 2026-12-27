import { Button, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle, Icon } from '@wrapt/ui';
import { ArrowLeft } from 'lucide-react';
import { Panel, TD, TH } from '@/shell/sdk';
import { useLiveFeed } from '../live-feed';
import { CsvButton } from './CsvButton';
import { useCanListUsers } from './DropoffDrawer';
import { clock } from './LiveEvents';

const NO_PII =
  'A user timeline needs access to personal analytics data (data class analytics.pii). Ask an admin for access.';

/**
 * A user's timeline (PA-FR-51): the latest events of one product user, newest first, with the
 * account of each. Only with `dc:analytics.pii`; without it nothing is asked for and a line says
 * who can see people. The title is the person's name from the link that opened it, never the id.
 * Opened in place of the drawer it came from (`onBack` returns to it).
 */
export function UserTimelineDrawer({
  userId,
  name,
  namespace,
  accountNames,
  onBack,
}: {
  userId: string;
  name: string | undefined;
  /** The namespace the user was found in; the feed needs it when several are configured. */
  namespace: string | undefined;
  accountNames: ReadonlyMap<string, string>;
  onBack: () => void;
}) {
  const allowed = useCanListUsers();
  const feed = useLiveFeed({
    namespace,
    filters: [{ field: 'user_id', op: 'eq', value: userId }],
    limit: 100,
    poll: false,
    enabled: allowed,
  });
  const title = name ? `Timeline of ${name}` : 'User timeline';
  const account = (id: string | null | undefined): string =>
    id ? (accountNames.get(id) ?? '') : '';
  return (
    <DrawerContent aria-label={title}>
      <DrawerHeader>
        <Button variant="ghost" size="sm" onClick={onBack}>
          <Icon icon={ArrowLeft} size={14} />
          Back
        </Button>
        <DrawerTitle>{title}</DrawerTitle>
      </DrawerHeader>
      <DrawerBody>
        {!allowed ? (
          <p className="text-fg-3">{NO_PII}</p>
        ) : (
          <Panel
            title="Events"
            actions={
              <CsvButton
                name={['user-timeline']}
                header={['Time', 'Event', 'Workspace', 'Page']}
                rows={feed.events.map((e) => [e.timestamp, e.event, account(e.account_id), e.path])}
              />
            }
          >
            {feed.isError ? (
              <p role="alert" className="text-bad-ink">
                The timeline could not be loaded.
              </p>
            ) : feed.isPending ? (
              <p role="status" className="text-fg-3">
                Loading
              </p>
            ) : feed.events.length === 0 ? (
              <p className="text-fg-3">No events yet</p>
            ) : (
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>Time</th>
                    <th className={TH}>Event</th>
                    <th className={TH}>Workspace</th>
                    <th className={TH}>Page</th>
                  </tr>
                </thead>
                <tbody>
                  {feed.events.map((e) => (
                    <tr key={e.uuid} className="group/row">
                      <td className={`${TD} whitespace-nowrap tabular-nums text-fg-2`}>
                        {clock(e.timestamp)}
                      </td>
                      <td className={`${TD} font-mono text-[12px]`}>{e.event}</td>
                      <td className={`${TD} text-fg-2`}>{account(e.account_id)}</td>
                      <td className={`${TD} font-mono text-[11.5px] text-fg-2`}>{e.path}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </Panel>
        )}
      </DrawerBody>
    </DrawerContent>
  );
}
