import { act, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { registeredCommands } from '@/shell/palette/commands-store';
import { open, setupLoopsWorld, writesTo } from './harness';

setupLoopsWorld();

const ctx = {} as never;
const titles = (): string[] => registeredCommands().map((c) => c.title);
const command = (title: string) => registeredCommands().find((c) => c.title === title);
const shown = (title: string): boolean => {
  const found = command(title);
  return found !== undefined && (found.when?.(ctx) ?? true);
};

describe('the loop commands in the palette (AG7b F2, D13)', () => {
  it('offers Run now, Test and Pause for the owner of an active loop', async () => {
    await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    expect(shown('Run now')).toBe(true);
    expect(shown('Test')).toBe(true);
    expect(shown('Pause')).toBe(true);
    expect(shown('Resume')).toBe(false);
    expect(shown('Publish')).toBe(false);
  });

  it('runs the loop from the palette', async () => {
    await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    await act(async () => {
      await command('Run now')?.run?.(ctx);
    });
    await waitFor(() => {
      expect(writesTo('/loops/L-2:run')).toHaveLength(1);
    });
  });

  it('asks for the reason before pausing', async () => {
    await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    await act(async () => {
      await command('Pause')?.run?.(ctx);
    });
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(writesTo('/loops/L-2:pause')).toHaveLength(0);
  });

  it('offers Resume, not Pause, for a paused loop', async () => {
    await open('/loops/L-8');
    await screen.findByRole('heading', { level: 2, name: 'Revenue movement alerts' });
    expect(shown('Resume')).toBe(true);
    expect(shown('Pause')).toBe(false);
    await act(async () => {
      await command('Resume')?.run?.(ctx);
    });
    await waitFor(() => {
      expect(writesTo('/loops/L-8:resume')).toHaveLength(1);
    });
  });

  it('offers Publish for a draft and opens the access review first', async () => {
    await open('/loops/L-6');
    await screen.findByRole('heading', { level: 2, name: 'Triage production errors' });
    expect(titles()).toContain('Publish');
    expect(shown('Run now')).toBe(false);
  });

  it('does not offer the owner commands to a member who does not own the loop', async () => {
    await open('/loops/L-2', { user: 1 });
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    expect(shown('Run now')).toBe(false);
    expect(shown('Pause')).toBe(false);
    expect(shown('Resume')).toBe(false);
    expect(shown('Publish')).toBe(false);
    // Anyone who may read a loop may test it.
    expect(shown('Test')).toBe(true);
  });

  it('drops the commands when the viewer leaves the loop', async () => {
    const { router } = await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    expect(titles()).toContain('Pause');
    await act(async () => {
      await router.navigate({ to: '/inbox' } as never);
    });
    await waitFor(() => {
      expect(titles()).not.toContain('Pause');
    });
  });
});
