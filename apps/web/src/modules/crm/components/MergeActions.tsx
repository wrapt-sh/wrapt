import { Button, Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { MoreHorizontal } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { MergeDialog, type MergeKind, type MergeRef } from './MergeDialog';

/**
 * The "more" menu of a company or a person (CC6 D21): "Merge into…", for admins only (a member
 * never sees a control the server would refuse); the company page adds its copy items for everyone. The mockup has no merge flow, so the menu
 * is the mockup's `.tmenu` pattern with a ghost icon button.
 */
function MergeMenu({
  kind,
  label,
  from,
  onMerged,
  extra,
}: {
  kind: MergeKind;
  label: string;
  from: MergeRef;
  onMerged: (survivor: MergeRef) => void;
  /** More items for everyone, before "Merge into…" (the page's Copy link and Copy key). */
  extra?: ReactNode;
}) {
  const user = useCurrentUser();
  const [merging, setMerging] = useState(false);
  const admin = user.role === 'admin';
  if (!admin && !extra) return null;
  return (
    <>
      <Menu>
        <MenuTrigger render={<Button size="sm" variant="ghost" />} aria-label={label}>
          <Icon icon={MoreHorizontal} size={16} />
        </MenuTrigger>
        <MenuContent>
          {extra}
          {admin ? (
            <MenuItem
              onClick={() => {
                setMerging(true);
              }}
            >
              Merge into…
            </MenuItem>
          ) : null}
        </MenuContent>
      </Menu>
      {merging ? (
        <MergeDialog
          kind={kind}
          from={from}
          onClose={() => {
            setMerging(false);
          }}
          onMerged={onMerged}
        />
      ) : null}
    </>
  );
}

/**
 * Where the company's surface sits after a merge: the drawer replaces `?peek=` (no new history
 * entry), the page replaces its route.
 */
export function CompanyActions({
  company,
  surface,
  extra,
}: {
  company: MergeRef;
  surface: 'drawer' | 'page';
  extra?: ReactNode;
}) {
  const router = useRouter();
  return (
    <MergeMenu
      kind="company"
      label="Company actions"
      from={company}
      {...(extra ? { extra } : {})}
      onMerged={(survivor) => {
        if (surface === 'page')
          void router.navigate({
            to: '/crm/companies/$key',
            params: { key: survivor.key },
            replace: true,
          } as never);
        else
          void router.navigate({
            to: '.',
            params: true,
            search: (prev: Record<string, unknown>) => ({ ...prev, peek: survivor.key }),
            hash: true,
            state: router.state.location.state.peekPushed === true ? { peekPushed: true } : {},
            replace: true,
            resetScroll: false,
          } as never);
      }}
    />
  );
}

export function PersonActions({ person }: { person: MergeRef }) {
  const router = useRouter();
  return (
    <MergeMenu
      kind="person"
      label="Person actions"
      from={person}
      onMerged={(survivor) => {
        void router.navigate({
          to: '/crm/people/$key',
          params: { key: survivor.key },
          replace: true,
        } as never);
      }}
    />
  );
}
