import { Drawer } from '@wrapt/ui';
import { render } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { FunnelQuery } from '../types';
import { AccountDrawer } from './AccountDrawer';
import { DropoffDrawer } from './DropoffDrawer';
import { UserTimelineDrawer } from './UserTimelineDrawer';

const feed = vi.hoisted(() => vi.fn());

vi.mock('../live-feed', () => ({
  useLiveFeed: (args: unknown) => {
    feed(args);
    return { events: [], isError: false, isPending: false };
  },
}));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useCurrentUser: () => ({ dataClasses: ['dc:analytics.pii'] }),
}));
vi.mock('../use-set-search', () => ({ useSetSearch: () => vi.fn() }));

beforeEach(() => {
  feed.mockClear();
});

describe('the user timeline with several namespaces (review finding 7)', () => {
  it('asks the feed for the namespace it was opened from', () => {
    render(
      <Drawer open>
        <UserTimelineDrawer
          userId="u-1"
          name="Maya Chen"
          namespace="acme"
          accountNames={new Map()}
          onBack={vi.fn()}
        />
      </Drawer>,
    );
    expect(feed).toHaveBeenCalledWith(
      expect.objectContaining({
        namespace: 'acme',
        filters: [{ field: 'user_id', op: 'eq', value: 'u-1' }],
      }),
    );
  });

  it('is opened with the account drawer namespace', () => {
    render(
      <AccountDrawer
        search={{ account: 'harbor/northwind', user: 'u-1', uname: 'Maya Chen' } as never}
        names={new Map()}
      />,
    );
    expect(feed).toHaveBeenCalledWith(expect.objectContaining({ namespace: 'harbor' }));
  });

  it('is opened with the funnel namespace from a drop-off list', () => {
    const query = {
      kind: 'funnel',
      namespace: 'harbor',
      steps: [{ event: 'signup' }, { event: 'purchase' }],
    } as unknown as FunnelQuery;
    render(
      <DropoffDrawer
        query={query}
        step={1}
        user="u-1"
        userName="Maya Chen"
        onUser={vi.fn()}
        onClose={vi.fn()}
      />,
    );
    expect(feed).toHaveBeenCalledWith(expect.objectContaining({ namespace: 'harbor' }));
  });
});
