import type {
  LimaImageSource,
  LimaRunnerState,
  LimaSizes,
  LimaStepId,
  LimaStepState,
} from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import {
  LIMA_IMAGE_LABEL,
  LIMA_STATE_TEXT,
  LIMA_STEP_LABEL,
  LIMA_STEP_STATE_TEXT,
  limaSizeText,
  limaStepText,
} from './lima-copy';

/*
 * The words of the Lima panel. The records below name every member of the generated unions, so a
 * new step, state or image source from the API fails to compile here until it has its words.
 */
const STEPS: Record<LimaStepId, true> = {
  lima: true,
  vm: true,
  guard: true,
  plane: true,
  image: true,
  runner: true,
};
const STEP_STATES: Record<LimaStepState, true> = {
  todo: true,
  running: true,
  done: true,
  skipped: true,
  failed: true,
};
const STATES: Record<LimaRunnerState, true> = {
  off: true,
  setting_up: true,
  starting: true,
  running: true,
  failed: true,
  stopping: true,
};
const IMAGES: Record<LimaImageSource, true> = { published: true, source: true, none: true };

const NOW = Date.parse('2026-12-02T14:40:00.000Z');
const ago = (minutes: number, seconds = 0) =>
  new Date(NOW - minutes * 60_000 - seconds * 1000).toISOString();

describe('lima copy', () => {
  it('labels every setup step, in the words of the screen', () => {
    for (const id of Object.keys(STEPS) as LimaStepId[]) expect(LIMA_STEP_LABEL[id]).not.toBe('');
    expect(LIMA_STEP_LABEL.lima).toBe('Check Lima');
    expect(LIMA_STEP_LABEL.vm).toBe('Create the virtual machine');
    expect(LIMA_STEP_LABEL.guard).toBe('Limit what the VM can reach on this Mac');
    expect(LIMA_STEP_LABEL.plane).toBe('Start the image mirror');
    expect(LIMA_STEP_LABEL.image).toBe('Put the thread image in the VM');
    expect(LIMA_STEP_LABEL.runner).toBe('Add the runner');
  });

  it('has the text of every step state', () => {
    for (const state of Object.keys(STEP_STATES) as LimaStepState[])
      expect(LIMA_STEP_STATE_TEXT[state]).not.toBe('');
    expect(LIMA_STEP_STATE_TEXT.todo).toBe('Waiting');
    expect(LIMA_STEP_STATE_TEXT.done).toBe('Done');
    expect(LIMA_STEP_STATE_TEXT.skipped).toBe('Skipped');
    expect(LIMA_STEP_STATE_TEXT.failed).toBe('Failed');
  });

  it('has the text of every runner state', () => {
    for (const state of Object.keys(STATES) as LimaRunnerState[])
      expect(LIMA_STATE_TEXT[state]).not.toBe('');
    expect(LIMA_STATE_TEXT.setting_up).toBe('Setting up');
    expect(LIMA_STATE_TEXT.stopping).toBe('Stopping');
  });

  it('labels both image sources, and says when there is none', () => {
    for (const source of Object.keys(IMAGES) as LimaImageSource[])
      expect(LIMA_IMAGE_LABEL[source]).not.toBe('');
    expect(LIMA_IMAGE_LABEL.source).toBe('Built from the source on this Mac');
    expect(LIMA_IMAGE_LABEL.published).toBe('A published thread image');
  });

  it('writes the sizes in one line', () => {
    const sizes: LimaSizes = { cpus: 4, memory_gib: 8, disk_gib: 60 };
    expect(limaSizeText(sizes)).toBe('4 CPUs · 8 GB memory · 60 GB disk');
    expect(limaSizeText({ cpus: 1, memory_gib: 2, disk_gib: 20 })).toBe(
      '1 CPU · 2 GB memory · 20 GB disk',
    );
  });

  it('says how long a running step has run, in whole minutes', () => {
    expect(limaStepText({ id: 'image', state: 'running', started_at: ago(4, 30) }, NOW)).toBe(
      'Running · 4 min',
    );
    expect(limaStepText({ id: 'image', state: 'running', started_at: ago(0, 40) }, NOW)).toBe(
      'Running',
    );
    expect(limaStepText({ id: 'image', state: 'running' }, NOW)).toBe('Running');
    // A clock a little behind the server's never shows a negative time.
    expect(limaStepText({ id: 'image', state: 'running', started_at: ago(-2) }, NOW)).toBe(
      'Running',
    );
  });

  it('gives the other step states their plain word', () => {
    expect(limaStepText({ id: 'vm', state: 'done', started_at: ago(9) }, NOW)).toBe('Done');
    expect(limaStepText({ id: 'vm', state: 'todo' }, NOW)).toBe('Waiting');
    expect(limaStepText({ id: 'vm', state: 'skipped' }, NOW)).toBe('Skipped');
    expect(limaStepText({ id: 'vm', state: 'failed', started_at: ago(3) }, NOW)).toBe('Failed');
  });
});
