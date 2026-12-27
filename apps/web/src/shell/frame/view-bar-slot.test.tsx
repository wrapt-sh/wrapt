import { act, render, screen, within } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import { ViewBarSlot } from '@/shell/sdk';
import { ViewBar } from './ViewBar';
import { ViewBarProvider } from './ViewBarSlot';

describe('view bar slots (D30)', () => {
  it('renders tabs after the title and actions after the spacer, outside the screen', () => {
    render(
      <ViewBarProvider>
        <ViewBar title="Tasks" />
        <section aria-label="Screen">
          <ViewBarSlot placement="tabs">
            <button>Board</button>
          </ViewBarSlot>
          <ViewBarSlot placement="end">
            <button>New task</button>
          </ViewBarSlot>
        </section>
      </ViewBarProvider>,
    );
    const bar = screen.getByRole('heading', { name: 'Tasks' }).parentElement;
    if (!bar) throw new Error('Missing view bar');
    expect(within(bar).getByRole('button', { name: 'Board' })).toBeInTheDocument();
    expect(within(bar).getByRole('button', { name: 'New task' })).toBeInTheDocument();
    expect(screen.getByRole('region', { name: 'Screen' })).toBeEmptyDOMElement();
    expect([...bar.children].map((el) => el.getAttribute('data-view-bar') ?? el.tagName)).toEqual([
      'H1',
      'tabs',
      'spacer',
      'end',
    ]);
  });

  it('keeps several slots in mount order, updates their contents and removes them on unmount', () => {
    function Demo({ later = false, show = true, label = 'First' }) {
      return (
        <ViewBarProvider>
          <ViewBar title="Tasks" />
          {later && (
            <ViewBarSlot placement="end">
              <button>Later</button>
            </ViewBarSlot>
          )}
          {show && (
            <ViewBarSlot placement="end">
              <button>{label}</button>
            </ViewBarSlot>
          )}
          <ViewBarSlot placement="end">
            <button>Second</button>
          </ViewBarSlot>
        </ViewBarProvider>
      );
    }
    const { rerender } = render(<Demo />);
    const names = () => screen.getAllByRole('button').map((el) => el.textContent);
    expect(names()).toEqual(['First', 'Second']);
    rerender(<Demo later label="Updated" />);
    expect(names()).toEqual(['Updated', 'Second', 'Later']);
    rerender(<Demo later show={false} />);
    expect(names()).toEqual(['Second', 'Later']);
  });

  it('renders nothing without a frame provider or without a mounted view bar', () => {
    const { container, rerender } = render(<ViewBarSlot placement="tabs">Hidden</ViewBarSlot>);
    expect(container).toBeEmptyDOMElement();
    rerender(
      <ViewBarProvider>
        <ViewBarSlot placement="end">Hidden</ViewBarSlot>
      </ViewBarProvider>,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it('cleans up portals when the view bar unmounts and restores them when it mounts again', () => {
    let toggle: (() => void) | undefined;
    function Demo() {
      const [show, setShow] = useState(true);
      toggle = () => {
        setShow((current) => !current);
      };
      return (
        <ViewBarProvider>
          {show && <ViewBar title="Tasks" />}
          <ViewBarSlot placement="tabs">
            <button>Board</button>
          </ViewBarSlot>
        </ViewBarProvider>
      );
    }
    render(<Demo />);
    expect(screen.getByRole('button', { name: 'Board' })).toBeInTheDocument();
    act(() => {
      toggle?.();
    });
    expect(screen.queryByRole('button', { name: 'Board' })).toBeNull();
    act(() => {
      toggle?.();
    });
    const heading = screen.getByRole('heading', { name: 'Tasks' });
    heading.focus();
    expect(heading).toHaveFocus();
    expect(heading).toHaveAttribute('data-view-heading');
    expect(screen.getByRole('button', { name: 'Board' })).toBeInTheDocument();
  });
});
