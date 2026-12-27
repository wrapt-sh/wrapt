import { render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import * as sdk from '../sdk';
import type { Command } from '../sdk';
import {
  assertUniqueCommandIds,
  registeredCommands,
  useCommand,
  useCommandStore,
} from './commands-store';

const cmd = (id: string, title = id): Command => ({ id, title, href: '/inbox' });

function Registers({ commands }: { commands: Command | readonly Command[] }) {
  useCommand(commands);
  return null;
}

describe('useCommand', () => {
  it('adds commands while mounted and removes them on unmount', () => {
    expect(registeredCommands()).toEqual([]);
    const { unmount } = render(<Registers commands={[cmd('x.one'), cmd('x.two')]} />);
    expect(registeredCommands().map((c) => c.id)).toEqual(['x.one', 'x.two']);
    unmount();
    expect(registeredCommands()).toEqual([]);
  });

  it('accepts one command', () => {
    const { unmount } = render(<Registers commands={cmd('x.one')} />);
    expect(registeredCommands().map((c) => c.id)).toEqual(['x.one']);
    unmount();
  });

  it('reads the latest closures without re-registering on every render', () => {
    const { rerender, unmount } = render(<Registers commands={[cmd('x.one', 'First')]} />);
    const before = useCommandStore.getState().registrations;
    rerender(<Registers commands={[cmd('x.one', 'Renamed')]} />);
    expect(useCommandStore.getState().registrations).toBe(before);
    expect(registeredCommands()[0]?.title).toBe('Renamed');
    unmount();
  });

  it('re-registers when the ids change', () => {
    const { rerender, unmount } = render(<Registers commands={[cmd('x.one')]} />);
    rerender(<Registers commands={[cmd('x.two')]} />);
    expect(registeredCommands().map((c) => c.id)).toEqual(['x.two']);
    unmount();
  });

  it('throws in development on a duplicate id, within one call and across components', () => {
    expect(() => {
      assertUniqueCommandIds([cmd('x.one'), cmd('x.one')], 'test');
    }).toThrow(/Duplicate command id "x.one"/);
    const spy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const first = render(<Registers commands={[cmd('x.dup')]} />);
    expect(() => render(<Registers commands={[cmd('x.dup')]} />)).toThrow(/Duplicate command id/);
    first.unmount();
    spy.mockRestore();
    expect(registeredCommands()).toEqual([]);
  });
});

describe('useCommand revision', () => {
  it('every host render bumps the revision so an open palette re-reads the commands', () => {
    const { rerender, unmount } = render(
      <Registers commands={{ ...cmd('x.one', 'First'), run: () => undefined }} />,
    );
    const before = useCommandStore.getState().revision;
    rerender(<Registers commands={{ ...cmd('x.one', 'First'), run: () => undefined }} />);
    expect(useCommandStore.getState().revision).toBe(before + 1);
    unmount();
  });

  it('is not part of the SDK', () => {
    expect(Object.keys(sdk)).not.toContain('useCommandStore');
    expect(Object.keys(sdk)).not.toContain('registeredCommands');
  });
});
