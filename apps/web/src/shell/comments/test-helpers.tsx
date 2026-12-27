import { QueryClientProvider, onlineManager } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { RealtimeProvider } from '@wrapt/api-client/realtime/react';
import { createMockRealtimeServer } from '@wrapt/api-client/realtime/testing';
import { render, cleanup, configure, type RenderResult } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, vi } from 'vitest';
import type { ReactNode } from 'react';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { registryFromLayer } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockComments, resetMockComments } from '@/mocks/comments';
import { resetMockState, startMockSession } from '@/mocks/state';
import {
  createDefaultShellServices,
  ShellServicesContext,
  type ShellServices,
} from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '@/test/data-layer';
import type { RichTextEditorProps } from '@wrapt/editor';

const { probe } = vi.hoisted(() => ({
  probe: vi.fn<(props: RichTextEditorProps) => void>(),
}));

export const editorProbe = probe;

// The public editor contract: local typing is debounced, blur/unmount flush, and Mod-Enter
// supplies the current Markdown even when React has not committed the host's onChange yet.
// Escape reaches the host callback only when a picker has not consumed it.
vi.mock('@wrapt/editor', async () => {
  const { useCallback, useEffect, useLayoutEffect, useRef } = await import('react');
  return {
    RichTextEditor: (props: RichTextEditorProps) => {
      probe(props);
      const input = useRef<HTMLTextAreaElement>(null);
      const latest = useRef(props);
      const last = useRef(props.value);
      const localValue = useRef(props.value ?? '');
      const pending = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
      useLayoutEffect(() => {
        latest.current = props;
        if (props.value !== last.current && input.current) {
          input.current.value = props.value ?? '';
          localValue.current = props.value ?? '';
          last.current = props.value;
        }
      });
      const flush = useCallback((final = false) => {
        if (pending.current === undefined && !final) return;
        clearTimeout(pending.current);
        pending.current = undefined;
        last.current = localValue.current;
        latest.current.onChange?.(last.current);
      }, []);
      // A host must tolerate the editor's final onChange after its own unmount cleanup,
      // including when submission has already flushed the same Markdown.
      useEffect(
        () => () => {
          flush(true);
        },
        [flush],
      );
      useEffect(() => {
        if (props.autoFocus && input.current) {
          input.current.focus();
          input.current.setSelectionRange(input.current.value.length, input.current.value.length);
        }
      }, [props.autoFocus]);
      useEffect(() => {
        const editor = input.current;
        if (!editor) return;
        const escape = (event: KeyboardEvent) => {
          if (event.key !== 'Escape' || event.isComposing) return;
          if (!event.defaultPrevented) latest.current.onEscape?.();
          // ProseMirror handles the native event before the host's bubbling listener runs.
          event.preventDefault();
        };
        editor.addEventListener('keydown', escape);
        return () => {
          editor.removeEventListener('keydown', escape);
        };
      }, []);
      return (
        <textarea
          ref={input}
          aria-label={props.ariaLabel}
          defaultValue={props.value}
          readOnly={props.readOnly}
          placeholder={props.placeholder}
          onChange={(event) => {
            localValue.current = event.currentTarget.value;
            clearTimeout(pending.current);
            pending.current = setTimeout(flush, 150);
          }}
          onBlur={() => {
            flush();
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
              event.preventDefault();
              flush();
              props.onSubmit?.(event.currentTarget.value);
            }
          }}
        />
      );
    },
  };
});

export const commentsServer = setupServer(...handlers);
export const commentUser =
  MOCK_USERS[0]?.user ??
  (() => {
    throw new Error('fixture');
  })();
const disposers: (() => void)[] = [];
export function setupCommentTests() {
  configure({ asyncUtilTimeout: 5000 });
  beforeAll(() => {
    commentsServer.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    commentsServer.close();
  });
  beforeEach(() => {
    editorProbe.mockClear();
    localStorage.clear();
    sessionStorage.clear();
    resetMockState();
    resetMockComments();
    mockComments.recordAbortEnd = true;
    takeNotifications();
    const session = startMockSession(commentUser.id);
    sessionStore
      .getState()
      .setSession({ csrfToken: session.csrfToken, userId: commentUser.id, role: 'admin' });
  });
  afterEach(() => {
    cleanup();
    for (const dispose of disposers.splice(0).reverse()) dispose();
    commentsServer.resetHandlers();
    commentsServer.events.removeAllListeners();
    setDataLayer(undefined);
    sessionStore.getState().reset();
    onlineManager.setOnline(true);
    maintenanceStore.getState().setMaintenance({ read_only: false });
    vi.restoreAllMocks();
  });
}
export async function mountComments(
  ui: ReactNode,
  options: {
    role?: 'member' | 'admin' | 'guest';
    realtime?: boolean;
    services?: Partial<ShellServices>;
    /**
     * Retry network failures as the app does (`src/query-client.ts`). Under a loaded runner Node's
     * fetch can fail a page request that starts right after an aborted one for the same page.
     */
    retryNetwork?: boolean;
  } = {},
): Promise<
  RenderResult & {
    queryClient: ReturnType<typeof newQueryClient>;
    services: ShellServices;
    layer: ReturnType<typeof createDataLayer>;
    socket: ReturnType<typeof createMockRealtimeServer>;
    client: RealtimeClient;
  }
> {
  const role = options.role ?? 'member',
    queryClient = newQueryClient(),
    base = createDefaultShellServices();
  queryClient.setDefaultOptions({
    ...queryClient.getDefaultOptions(),
    mutations: { ...queryClient.getDefaultOptions().mutations, retryDelay: 10 },
    ...(options.retryNetwork
      ? {
          queries: {
            ...queryClient.getDefaultOptions().queries,
            retry: (count: number, error: unknown) =>
              count < 2 && (error as { status?: unknown }).status === 0,
            retryDelay: 10,
          },
        }
      : {}),
  });
  const services: ShellServices = {
    ...base,
    user: { ...base.user, ...commentUser, name: commentUser.display_name, role },
    api: createAppApi({ release: 'test' }),
    ...options.services,
  };
  const layer = createDataLayer(queryClient, {
    registry: services.registry,
    viewer: () => ({ role, features: [] }),
  });
  setDataLayer(layer);
  const socket = createMockRealtimeServer();
  const client = new RealtimeClient({
    url: 'ws://localhost/api/v1/ws',
    client: 'web/test',
    WebSocket: socket.WebSocket,
    onlineTarget: new EventTarget(),
    visibilityTarget: new EventTarget(),
    random: () => 0,
  });
  const attachment = options.realtime
    ? attachToQueryClient(queryClient, client, registryFromLayer(layer), {
        invalidate: (filters) => layer.readEpochs.invalidate(filters),
      })
    : undefined;
  if (options.realtime) client.connect();
  const root = createRootRoute({
    component: () => (
      <ShellServicesContext value={services}>
        <h1>Task</h1>
        {ui}
      </ShellServicesContext>
    ),
  });
  const router = createRouter({
    routeTree: root,
    // The comment components read the shell services from the router context, as in the app.
    context: { queryClient, shell: services },
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  const view = render(
    <QueryClientProvider client={queryClient}>
      {options.realtime ? (
        <RealtimeProvider client={client}>
          <RouterProvider router={router} />
        </RealtimeProvider>
      ) : (
        <RouterProvider router={router} />
      )}
    </QueryClientProvider>,
  );
  disposers.push(() => {
    attachment?.detach();
    client.stop();
    layer.dispose();
    queryClient.clear();
  });
  return { ...view, queryClient, services, layer, socket, client };
}
export const commentReads = () => mockComments.requests.filter((r) => r.method === 'GET');
export const commentWrites = () => mockComments.requests.filter((r) => r.method !== 'GET');
export function maxConcurrentReads() {
  const events = commentReads()
    .flatMap((r) => [
      { time: r.startedAt, n: 1 },
      ...(r.endedAt === undefined ? [] : [{ time: r.endedAt, n: -1 }]),
    ])
    .sort((a, b) => a.time - b.time || a.n - b.n);
  let current = 0,
    max = 0;
  for (const e of events) {
    current += e.n;
    max = Math.max(max, current);
  }
  return max;
}
