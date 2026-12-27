import { Drawer, DrawerContent, DrawerTitle, Icon } from '@wrapt/ui';
import { Link, Navigate, useParams } from '@tanstack/react-router';
import { ChevronLeft } from 'lucide-react';
import { lazy, Suspense, useRef, type ReactNode } from 'react';
import { useFillViewport, usePhoneLayout, useShortcut, useShortcutScope } from '@/shell/sdk';
import { useInfoPanel } from '../hooks/use-info-panel';
import { useNewThread } from '../hooks/use-new-thread';
import { useThreadSearch } from '../hooks/use-thread-search';
import { ThreadList } from './ThreadList';

const InfoPanel = lazy(() => import('../context/InfoPanel'));

/*
 * Mockup `threads.css` 4 to 5 and 290 to 291: 272 | 1fr, plus a 300 px Info panel when it is open;
 * below 1240 px 248 | 1fr (| 280); below 861 px the three parts stack and the panel sits
 * under the conversation.
 */
const BASE =
  'grid min-h-0 grid-cols-[minmax(0,1fr)] grid-rows-[auto_auto_auto] min-[861px]:h-(--threads-h) min-[861px]:grid-rows-none';
/** Phone (OS3e): one full-height step; the list or the chat scrolls inside it. */
const PHONE_BASE =
  'grid h-(--threads-h) min-h-0 grid-cols-[minmax(0,1fr)] grid-rows-[minmax(0,1fr)]';
const WITHOUT_PANEL =
  'min-[861px]:grid-cols-[248px_minmax(0,1fr)] min-[1240px]:grid-cols-[272px_minmax(0,1fr)]';
const WITH_PANEL =
  'min-[861px]:grid-cols-[248px_minmax(0,1fr)_280px] min-[1240px]:grid-cols-[272px_minmax(0,1fr)_300px]';

/**
 * The Info panel (mockup `.ctx`): rendered only while `?info=1` is set. Without children it shows
 * the info of the thread in the URL.
 */
export function InfoAside({ children }: { children?: ReactNode }) {
  const { open } = useInfoPanel();
  const params = useParams({ strict: false });
  const key = typeof params.key === 'string' ? params.key : undefined;
  if (!open) return null;
  return (
    <aside
      aria-label="Thread info"
      className="flex min-h-0 flex-col gap-4.5 overflow-y-auto border-t border-line bg-bg px-4 pt-3.5 pb-6 min-[861px]:border-t-0 min-[861px]:border-l"
    >
      {children ??
        (key ? (
          <Suspense fallback={null}>
            <InfoPanel threadKey={key} />
          </Suspense>
        ) : null)}
    </aside>
  );
}

/** The phone's composer step header (mockup `.th-newh`): Back to the list, and the title. */
function NewHeader() {
  return (
    <div className="flex flex-nowrap items-center gap-2 border-b border-line px-3 py-1.5">
      <Link
        to="/threads"
        search={(previous) => ({ owner: previous.owner, agent: previous.agent })}
        aria-label="Back to threads"
        className="-ml-2 inline-grid size-11 shrink-0 place-items-center rounded-md text-fg-2 outline-offset-2 active:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
      >
        <Icon icon={ChevronLeft} size={20} />
      </Link>
      <h2 className="min-w-0 flex-1 truncate text-[13.5px] tracking-[-0.013em]">New thread</h2>
    </div>
  );
}

function Frame({ aside, children }: { aside: ReactNode | false; children: ReactNode }) {
  const frame = useRef<HTMLDivElement>(null);
  // Phone (OS3e): the list, then the chat, as two steps; Info opens in a bottom sheet.
  const phone = usePhoneLayout();
  useFillViewport(frame, '--threads-h', { phone, min: phone ? 240 : 320 });
  const { open: infoOpen, close: closeInfo } = useInfoPanel();
  const params = useParams({ strict: false });
  const search = useThreadSearch();
  const chatStep = phone && typeof params.key === 'string';
  // Phone: `/threads?new=1` is the composer step, under a header with Back; `/threads` is the list.
  const composeStep = phone && !chatStep && search.new !== undefined;
  const listStep = phone && !chatStep && !composeStep;
  const open = infoOpen && !phone;
  const sheetKey =
    chatStep && infoOpen && aside !== false && typeof params.key === 'string'
      ? params.key
      : undefined;
  const newThread = useNewThread();
  useShortcutScope('list:threads');
  useShortcut({
    id: 'threads.new',
    keys: 'c',
    scope: 'list:threads',
    group: 'Threads',
    label: 'New thread',
    run: newThread,
  });
  // `?new=1` is the composer: on a desktop that is `/threads`; on a phone `/threads?new=1`, which a
  // prefill link on the list (`?task=`, `?from=`) also opens, so the step survives the composer
  // taking those params off. Every other param travels along: the prefill (`task`, `title`,
  // `from`) and the list's filters; the project is in the path and stays.
  const wantsNew = search.new !== undefined;
  const elsewhere = typeof params.key === 'string';
  const prefill = search.task !== undefined || search.from !== undefined;
  const redirect = wantsNew ? !phone || elsewhere : phone && !elsewhere && prefill;
  if (redirect) {
    return (
      <Navigate
        to="/threads"
        search={
          ((previous: Record<string, unknown>) => ({
            ...Object.fromEntries(Object.entries(previous).filter(([name]) => name !== 'new')),
            ...(phone ? { new: 1 } : {}),
          })) as never
        }
        replace
      />
    );
  }
  return (
    <div
      ref={frame}
      data-slot="threads-frame"
      data-info={open && aside !== false ? 'open' : 'closed'}
      {...(phone ? { 'data-step': chatStep ? 'chat' : 'list' } : {})}
      className={
        phone ? PHONE_BASE : `${BASE} ${open && aside !== false ? WITH_PANEL : WITHOUT_PANEL}`
      }
    >
      {chatStep || composeStep ? null : <ThreadList />}
      {listStep ? null : (
        <div className="flex min-h-0 min-w-0 flex-col">
          {composeStep ? <NewHeader /> : null}
          {children}
        </div>
      )}
      {aside === false || phone ? null : aside}
      {sheetKey !== undefined ? (
        <Drawer
          open
          onOpenChange={(next) => {
            if (!next) closeInfo();
          }}
        >
          <DrawerContent className="px-4 pt-3.5 pb-6">
            <DrawerTitle className="sr-only">Thread info</DrawerTitle>
            <div className="flex min-h-0 flex-1 flex-col gap-4.5 overflow-y-auto">
              <Suspense fallback={null}>
                <InfoPanel threadKey={sheetKey} />
              </Suspense>
            </div>
          </DrawerContent>
        </Drawer>
      ) : null}
    </div>
  );
}

/**
 * The Sessions frame (AG6b C1): the list, the conversation column and the Info panel. `aside`
 * is the panel's content (`false` leaves the panel out, as the empty state does).
 */
export function ThreadsFrame({
  aside = <InfoAside />,
  children,
}: {
  aside?: ReactNode | false;
  children: ReactNode;
}) {
  return <Frame aside={aside}>{children}</Frame>;
}
