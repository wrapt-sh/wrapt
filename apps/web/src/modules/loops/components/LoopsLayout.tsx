import { Button, Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { useNavigate, useRouter } from '@tanstack/react-router';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useFillViewport, useShortcut, useShortcutScope, ViewBarSlot } from '@/shell/sdk';
import { listKeys, loopsSubtitle } from '../list-model';
import type { LoopSearch } from '../search-params';
import { useLoopList } from '../hooks/useLoopList';
import { useLoopsActivity } from '../hooks/useRunActivity';
import { LoopDialog } from './LazyDialogs';
import { LoopList } from './LoopList';

/**
 * The Loops frame (mockup `.split`, D6): the list in a column of 280 to 340 px and the screen
 * beside it; under 860 px the list sits above. `j` and `k` move the selection. `?new=1` opens the
 * loop dialog.
 */
export function LoopsLayout({
  currentKey,
  search,
  children,
}: {
  currentKey?: string | undefined;
  search?: LoopSearch | undefined;
  children: ReactNode;
}) {
  const frame = useRef<HTMLDivElement>(null);
  useFillViewport(frame, '--loops-h');
  const list = useLoopList();
  useLoopsActivity();
  const navigate = useNavigate();
  const router = useRouter();
  const keys = listKeys(list.groups);

  useShortcutScope('list:loops');
  const move = (step: 1 | -1): void => {
    if (keys.length === 0) return;
    const at = currentKey === undefined ? -1 : keys.indexOf(currentKey);
    const next = keys[Math.min(keys.length - 1, Math.max(0, at + step))];
    if (next !== undefined && next !== currentKey) {
      void navigate({ to: '/loops/$key', params: { key: next } });
    }
  };
  useShortcut({
    id: 'loops.next',
    keys: 'j',
    scope: 'list:loops',
    group: 'Loops',
    label: 'Next loop',
    run: () => {
      move(1);
    },
  });
  useShortcut({
    id: 'loops.previous',
    keys: 'k',
    scope: 'list:loops',
    group: 'Loops',
    label: 'Previous loop',
    run: () => {
      move(-1);
    },
  });

  const openNew = (): void => {
    void router.navigate({
      to: '.',
      search: (prev: Record<string, unknown>) => ({ ...prev, new: 1 }),
    } as never);
  };
  // `?prompt=` (a thread draft, up to 20,000 characters) is kept here once read and taken off the
  // URL, so it leaves the address bar and history; the dialog keeps the text until it closes.
  const wanted = search?.new === 1 ? search.prompt : undefined;
  const [prompt, setPrompt] = useState(wanted);
  if (wanted !== undefined && wanted !== prompt) setPrompt(wanted);
  if (search?.new !== 1 && prompt !== undefined) setPrompt(undefined);
  useEffect(() => {
    if (wanted === undefined) return;
    void router.navigate({
      to: '.',
      search: (prev: Record<string, unknown>) => {
        const rest = { ...prev };
        delete rest['prompt'];
        return rest;
      },
      replace: true,
    } as never);
  }, [wanted, router]);

  const closeDialog = (): void => {
    void router.navigate({
      to: '.',
      search: (prev: Record<string, unknown>) => {
        const rest = { ...prev };
        delete rest['new'];
        delete rest['template'];
        delete rest['prompt'];
        return rest;
      },
      replace: true,
    } as never);
  };

  return (
    <div
      ref={frame}
      className="grid min-h-0 grid-cols-1 min-[860px]:h-(--loops-h) min-[860px]:grid-cols-[minmax(280px,340px)_minmax(0,1fr)]"
    >
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {list.status === 'success' ? loopsSubtitle(list.items) : ''}
        </p>
        <Button variant="primary" onClick={openNew}>
          <Icon icon={Plus} size={14} />
          New loop
        </Button>
      </ViewBarSlot>
      <LoopList
        groups={list.groups}
        currentKey={currentKey}
        total={list.total}
        loaded={list.items.length}
        status={list.status}
        onRetry={list.refetch}
      />
      <div className="min-h-0 min-w-0 overflow-y-auto">{children}</div>
      {search?.new === 1 && (
        <LoopDialog
          mode="new"
          template={search.template}
          initialPrompt={prompt}
          onClose={closeDialog}
        />
      )}
    </div>
  );
}
