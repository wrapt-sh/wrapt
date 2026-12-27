import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockComments, resetMockComments } from './comments';
import { mockFiles } from './file-state';
import { mockLinks, resetMockLinks } from './links';
import { resetMockTasks, mockTasks } from './tasks';
import { seedDemoTasks } from './tasks-demo';
import { seedTaskSamples } from './task-samples';
import { mockThreads, resetMockThreads } from './threads';

const reset = () => {
  resetMockTasks();
  resetMockThreads();
  resetMockComments();
  resetMockLinks();
};
beforeEach(reset);
afterEach(reset);

const samples = Array.from({ length: 9 }, (_, n) => `T-${String(501 + n)}`);

describe('the task view samples', () => {
  it('adds three kinds of task with a one-line, a medium and a full brief beside the demo board', () => {
    seedDemoTasks();
    const before = mockTasks.items.size;
    seedTaskSamples();
    expect(mockTasks.items.size).toBe(before + 9 + 24);
    const tasks = samples.map((key) => mockTasks.items.get(key));
    expect(tasks.map((task) => task?.type)).toEqual([
      ...['dev', 'dev', 'dev'],
      ...['mkt', 'mkt', 'mkt'],
      ...['dev', 'dev', 'dev'],
    ]);
    const lengths = tasks.map((task) => task?.description_md.length ?? 0);
    for (const at of [0, 3, 6]) {
      const [minimal = 0, medium = 0, heavy = 0] = lengths.slice(at, at + 3);
      expect(minimal).toBeLessThan(40);
      expect(medium).toBeGreaterThan(300);
      expect(heavy).toBeGreaterThan(1500);
    }
    // Only values the real fields of each type accept.
    for (const task of tasks) {
      const fields = mockTasks.types.find((type) => type.key === task?.type)?.fields ?? [];
      expect(
        Object.keys(task?.custom ?? {}).every((key) => fields.some((f) => f.key === key)),
      ).toBe(true);
    }
  });

  it('points only at things the mock has', () => {
    seedDemoTasks();
    seedTaskSamples();
    for (const relation of mockTasks.relations.values())
      for (const end of [relation.from, relation.to])
        expect(mockTasks.items.has(end), end).toBe(true);
    for (const task of mockTasks.items.values())
      if (task.parent) expect(mockTasks.items.has(task.parent), task.parent).toBe(true);
    const about = [...mockThreads.threads.values()].filter((t) =>
      samples.includes(t.thread.task?.ref ?? ''),
    );
    expect(about).toHaveLength(9);
    for (const map of [mockComments.items, mockLinks.incoming])
      expect(samples.some((key) => map.has(key))).toBe(true);
    expect([...mockFiles.items.values()].every((file) => mockTasks.items.has(file.owner_ref))).toBe(
      true,
    );
  });
});
