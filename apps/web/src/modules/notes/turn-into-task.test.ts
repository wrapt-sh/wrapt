import { describe, expect, it, vi } from 'vitest';
import { turnIntoTaskAction } from './turn-into-task';

describe('turnIntoTaskAction', () => {
  it('opens a new task from the selection while Tasks is enabled', () => {
    const go = vi.fn();
    const action = turnIntoTaskAction(true, 'N-4', go);
    action.turnIntoTask?.('  Call   the\nclient ');
    expect(go).toHaveBeenCalledWith({ new: 1, title: 'Call the client', from: 'N-4' });
  });

  it('offers no action and links nowhere while Tasks is not enabled (PL7)', () => {
    const go = vi.fn();
    const action = turnIntoTaskAction(false, 'N-4', go);
    expect(action.turnIntoTask).toBeUndefined();
    expect(go).not.toHaveBeenCalled();
  });
});
