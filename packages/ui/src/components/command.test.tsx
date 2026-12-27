import { fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { Command, CommandInput, CommandList, type CommandGroupData } from './command';
import { buildLayout, moveActive, optionDomId, resolveActive } from './command-state';

const IDS = ['a', 'b', 'c'];

describe('moveActive', () => {
  it('next and prev step and wrap', () => {
    expect(moveActive(IDS, 'a', 'next')).toBe('b');
    expect(moveActive(IDS, 'c', 'next')).toBe('a');
    expect(moveActive(IDS, 'b', 'prev')).toBe('a');
    expect(moveActive(IDS, 'a', 'prev')).toBe('c');
  });
  it('from nothing, next is the first and prev is the last', () => {
    expect(moveActive(IDS, null, 'next')).toBe('a');
    expect(moveActive(IDS, null, 'prev')).toBe('c');
    expect(moveActive(IDS, 'gone', 'next')).toBe('a');
    expect(moveActive(IDS, 'gone', 'prev')).toBe('c');
  });
  it('first and last jump', () => {
    expect(moveActive(IDS, 'b', 'first')).toBe('a');
    expect(moveActive(IDS, 'b', 'last')).toBe('c');
  });
  it('is null without items', () => {
    for (const move of ['next', 'prev', 'first', 'last'] as const) {
      expect(moveActive([], 'a', move)).toBeNull();
    }
  });
});

describe('resolveActive (the ADR-0026 selection rule)', () => {
  it('keeps the active id while it is present, wherever it now sits', () => {
    expect(resolveActive(['x', 'y', 'b', 'a'], 'b', { moved: true, filtering: true })).toBe('b');
    expect(resolveActive(['x', 'y', 'b', 'a'], 'b', { moved: true, filtering: false })).toBe('b');
  });
  it('is the first item when the user has not moved since the last input change', () => {
    expect(resolveActive(['x', 'b'], 'b', { moved: false, filtering: true })).toBe('x');
  });
  it('is nothing when unmoved and the query is empty (nothing to confirm yet)', () => {
    expect(resolveActive(['x', 'b'], 'b', { moved: false, filtering: false })).toBeNull();
    expect(resolveActive(['x', 'b'], null, { moved: false, filtering: false })).toBeNull();
  });
  it('is the first item when the active id disappeared', () => {
    expect(resolveActive(['x', 'y'], 'b', { moved: true, filtering: false })).toBe('x');
    expect(resolveActive(['x', 'y'], null, { moved: true, filtering: false })).toBe('x');
  });
  it('is null without items', () => {
    expect(resolveActive([], 'a', { moved: true, filtering: true })).toBeNull();
  });
});

describe('optionDomId', () => {
  it('is a valid id token and injective for any string', () => {
    const ids = ['a b', 'a:b', 'a-b', 'T-101', 'é😀', '', '"><x', 'a b'];
    const dom = ids.map((id) => optionDomId('lb', id));
    expect(new Set(dom).size).toBe(ids.length);
    for (const d of dom) expect(d).toMatch(/^lb-[A-Za-z0-9-]*$/);
  });
});

describe('buildLayout', () => {
  it('flattens groups to rows, item ids and positions, dropping empty groups', () => {
    const layout = buildLayout([
      { id: 'g1', label: 'One', items: [{ id: 'a' }, { id: 'b' }] },
      { id: 'empty', label: 'None', items: [] },
      { id: 'g2', label: 'Two', items: [{ id: 'c' }] },
    ]);
    expect(layout.ids).toEqual(['a', 'b', 'c']);
    expect(layout.rows.map((r) => r.kind)).toEqual(['label', 'item', 'item', 'label', 'item']);
    expect(layout.groupStart).toEqual([0, 3]);
    expect(layout.itemRow).toEqual([1, 2, 4]);
    expect(layout.groups.map((g) => g.id)).toEqual(['g1', 'g2']);
  });
});

// ---------------------------------------------------------------------------------------------
// The component, keyboard only (jsdom): controlled and uncontrolled active id
// ---------------------------------------------------------------------------------------------

interface Item {
  id: string;
  title: string;
}
const group = (id: string, ids: string[]): CommandGroupData<Item> => ({
  id,
  label: id,
  items: ids.map((i) => ({ id: i, title: `Title ${i}` })),
});

function Wrapt({
  groups,
  onSelect = () => undefined,
  activeId,
  defaultActiveId,
  onActiveIdChange,
  multiselectable,
  selectedIds,
}: {
  groups: CommandGroupData<Item>[];
  onSelect?: (id: string) => void;
  activeId?: string | null;
  defaultActiveId?: string | null;
  onActiveIdChange?: (id: string | null) => void;
  multiselectable?: boolean;
  selectedIds?: ReadonlySet<string>;
}) {
  return (
    <Command
      groups={groups}
      onSelect={onSelect}
      renderItem={(item) => <span>{item.title}</span>}
      {...(activeId === undefined ? {} : { activeId })}
      {...(defaultActiveId === undefined ? {} : { defaultActiveId })}
      {...(onActiveIdChange ? { onActiveIdChange } : {})}
      {...(multiselectable === undefined ? {} : { multiselectable })}
      {...(selectedIds === undefined ? {} : { selectedIds })}
    >
      <CommandInput aria-label="Search" />
      <CommandList aria-label="Results" />
    </Command>
  );
}

const active = () => screen.getByRole('combobox').getAttribute('aria-activedescendant');
const key = (k: string) => {
  fireEvent.keyDown(screen.getByRole('combobox'), { key: k });
};

describe('Command', () => {
  it('keeps multiple selections independent of the active row across every option in both directions', () => {
    render(
      <Wrapt
        groups={[group('G', ['a', 'b', 'c', 'd'])]}
        multiselectable
        selectedIds={new Set(['b', 'd'])}
      />,
    );
    expect(screen.getByRole('listbox')).toHaveAttribute('aria-multiselectable', 'true');
    const options = screen.getAllByRole('option');
    const check = () => {
      expect(options.map((option) => option.getAttribute('aria-selected'))).toEqual([
        'false',
        'true',
        'false',
        'true',
      ]);
    };
    check();
    for (const direction of ['ArrowDown', 'ArrowUp']) {
      for (let i = 0; i < options.length; i++) {
        key(direction);
        check();
        expect(
          options
            .filter((option) => option.hasAttribute('data-highlighted'))
            .map((option) => option.id),
        ).toEqual([active()]);
      }
    }
  });

  it('keeps the single picker and palette selection on the active row across every option', () => {
    render(<Wrapt groups={[group('G', ['a', 'b', 'c'])]} selectedIds={new Set(['b'])} />);
    expect(screen.getByRole('listbox')).not.toHaveAttribute('aria-multiselectable');
    for (const direction of ['ArrowDown', 'ArrowUp']) {
      for (let i = 0; i < 3; i++) {
        key(direction);
        for (const option of screen.getAllByRole('option')) {
          expect(option).toHaveAttribute('aria-selected', String(option.id === active()));
        }
      }
    }
  });

  it('marks every option unselected when a multiple picker has no selected ids', () => {
    render(<Wrapt groups={[group('G', ['a', 'b'])]} multiselectable />);
    key('ArrowDown');
    for (const option of screen.getAllByRole('option'))
      expect(option).toHaveAttribute('aria-selected', 'false');
  });
  it('wires the combobox, listbox, groups and options', () => {
    render(<Wrapt groups={[group('G', ['a', 'b'])]} />);
    const input = screen.getByRole('combobox');
    const listbox = screen.getByRole('listbox', { name: 'Results' });
    expect(input).toHaveAttribute('aria-expanded', 'true');
    expect(input).toHaveAttribute('aria-autocomplete', 'list');
    expect(input.getAttribute('aria-controls')).toBe(listbox.id);
    expect(screen.getByRole('group', { name: 'G' })).toBeInTheDocument();
    expect(screen.getAllByRole('option')).toHaveLength(2);
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-posinset', '2');
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-setsize', '2');
  });

  it('moves with the arrows (wrapping), Home and End; Enter selects the active item', () => {
    const onSelect = vi.fn();
    render(<Wrapt groups={[group('G', ['a', 'b', 'c'])]} onSelect={onSelect} />);
    expect(active()).toBeNull();
    key('ArrowDown');
    const [a, b, c] = screen.getAllByRole('option');
    expect(active()).toBe(a?.id);
    expect(a).toHaveAttribute('data-highlighted');
    expect(a).toHaveAttribute('aria-selected', 'true');
    expect(b).toHaveAttribute('aria-selected', 'false');
    key('ArrowUp');
    expect(active()).toBe(c?.id);
    key('End');
    expect(active()).toBe(c?.id);
    key('Home');
    expect(active()).toBe(a?.id);
    key('ArrowDown');
    key('Enter');
    expect(onSelect).toHaveBeenCalledWith('b', { id: 'b', title: 'Title b' });
  });

  it('selects on click and ignores Enter without an active item', () => {
    const onSelect = vi.fn();
    render(<Wrapt groups={[group('G', ['a', 'b'])]} onSelect={onSelect} />);
    key('Enter');
    expect(onSelect).not.toHaveBeenCalled();
    fireEvent.click(screen.getAllByRole('option')[1] as HTMLElement);
    expect(onSelect).toHaveBeenCalledWith('b', expect.anything());
  });

  it('a pointer move makes an item active; the same coordinates do not', () => {
    render(<Wrapt groups={[group('G', ['a', 'b'])]} />);
    const [a, b] = screen.getAllByRole('option');
    fireEvent.pointerMove(b as HTMLElement, { clientX: 5, clientY: 5 });
    expect(active()).toBe(b?.id);
    key('ArrowUp');
    expect(active()).toBe(a?.id);
    // A scroll under a still pointer re-dispatches at the same position: ignored.
    fireEvent.pointerMove(b as HTMLElement, { clientX: 5, clientY: 5 });
    expect(active()).toBe(a?.id);
    fireEvent.pointerMove(b as HTMLElement, { clientX: 6, clientY: 5 });
    expect(active()).toBe(b?.id);
  });

  it('keeps the active item by id when a group is inserted above', () => {
    const { rerender } = render(<Wrapt groups={[group('N', ['n1', 'n2', 'n3'])]} />);
    key('ArrowDown');
    key('ArrowDown');
    const before = screen.getAllByRole('option')[1];
    expect(active()).toBe(before?.id);
    rerender(<Wrapt groups={[group('T', ['t1', 't2']), group('N', ['n1', 'n2', 'n3'])]} />);
    expect(active()).toBe(before?.id);
    expect(screen.getAllByRole('option').indexOf(before as HTMLElement)).toBe(3);
  });

  it('activates the first item after typing, and again when the active id vanished', () => {
    const { rerender } = render(<Wrapt groups={[group('N', ['n1', 'n2'])]} />);
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'n' } });
    expect(active()).toBe(screen.getAllByRole('option')[0]?.id);
    key('ArrowDown');
    rerender(<Wrapt groups={[group('X', ['x1', 'x2'])]} />);
    expect(active()).toBe(screen.getAllByRole('option')[0]?.id);
  });

  it('follows a controlled activeId and reports changes', () => {
    const onActiveIdChange = vi.fn();
    function Controlled() {
      const [id, setId] = useState<string | null>('c');
      return (
        <>
          <button
            type="button"
            onClick={() => {
              setId('b');
            }}
          >
            set b
          </button>
          <Wrapt
            groups={[group('G', ['a', 'b', 'c'])]}
            activeId={id}
            onActiveIdChange={(next) => {
              onActiveIdChange(next);
              setId(next);
            }}
          />
        </>
      );
    }
    render(<Controlled />);
    const options = screen.getAllByRole('option');
    expect(active()).toBe(options[2]?.id);
    key('ArrowDown');
    expect(onActiveIdChange).toHaveBeenLastCalledWith('a');
    expect(active()).toBe(options[0]?.id);
    fireEvent.click(screen.getByText('set b'));
    expect(active()).toBe(options[1]?.id);
  });

  it('starts from defaultActiveId', () => {
    render(<Wrapt groups={[group('G', ['a', 'b'])]} defaultActiveId="b" />);
    expect(active()).toBe(screen.getAllByRole('option')[1]?.id);
  });
});
