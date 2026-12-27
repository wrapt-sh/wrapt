import { describe, expectTypeOf, it } from 'vitest';
import type {
  ApprovalView,
  CapacityPreview,
  EntityChip,
  EventsPage,
  WraptView,
  MessagePosted,
  PoolBucket,
  Thread,
  ThreadCounts,
  ThreadEventV1,
  ThreadOptions,
  ThreadPill,
} from './types';

/* The module reads the generated contract (AG6b H1); these pin the shapes the screens depend on. */
describe('the Threads types are the generated contract', () => {
  it('has the shapes AG6a settled', () => {
    expectTypeOf<ThreadCounts>().toEqualTypeOf<{
      by_agent: Record<string, number>;
      finished: number;
      mine: number;
      open: number;
      running: number;
    }>();
    expectTypeOf<WraptView>().toEqualTypeOf<{ skills: string[]; tools: string[] }>();
    expectTypeOf<MessagePosted>().toEqualTypeOf<{ queued: boolean; seq: number }>();
    expectTypeOf<NonNullable<Thread['loop_run']>>().toEqualTypeOf<EntityChip>();
    expectTypeOf<NonNullable<PoolBucket['holders']>>().toEqualTypeOf<EntityChip[]>();
    expectTypeOf<NonNullable<ThreadOptions['capacity']>>().toEqualTypeOf<
      Record<string, CapacityPreview>
    >();
    expectTypeOf<ApprovalView['request']>().toEqualTypeOf<unknown>();
    expectTypeOf<EventsPage['next_from']>().toEqualTypeOf<number | null | undefined>();
    expectTypeOf<ThreadPill>().toEqualTypeOf<
      | 'running'
      | 'starting'
      | 'waiting_for_you'
      | 'idle'
      | 'suspended'
      | 'queued'
      | 'done'
      | 'failed'
    >();
  });

  it('narrows a v1 event by kind', () => {
    const e = {} as ThreadEventV1;
    if (e.kind === 'tool.completed') {
      expectTypeOf(e.data.status).toEqualTypeOf<'ok' | 'error' | 'denied'>();
      expectTypeOf(e.data.output).toEqualTypeOf<string | undefined>();
    }
    if (e.kind === 'system') expectTypeOf(e.data.code).toEqualTypeOf<string>();
  });
});
