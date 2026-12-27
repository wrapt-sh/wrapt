import { seedMockHomeDayCrm } from './crm';
import { seedMockHomeDayLoops } from './loops';
import { seedMockHomeDayMeetings } from './meetings';
import { seedMockHomeDayThreads } from './threads';

/**
 * Home's HL4 day (E9, E10): the rows that fill
 * "Suggested for you" and Live now for Maya on 2026-10-20, the day the visual specs freeze the
 * clock on: two `suggested` action items of hers on today's M-48, Quillstack's follow-up due that
 * day, her thread TH-11 that failed that morning, and a run of L-7 at work. The Home captures ask
 * for it with `localStorage['wrapt.mock.homeDay'] = '1'` (`boot.ts`); it is off by default, so the
 * other captures keep the same world. The source tests call it after the module resets.
 */
export function seedMockHomeDay(): void {
  seedMockHomeDayMeetings();
  seedMockHomeDayCrm();
  seedMockHomeDayThreads();
  seedMockHomeDayLoops();
}
