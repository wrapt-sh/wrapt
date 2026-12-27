import { render, screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { FieldDiff, type FieldDiffRow } from './field-diff';

const row = (overrides: Partial<FieldDiffRow> = {}): FieldDiffRow => ({
  field: 'title',
  label: 'Title',
  value_type: 'text',
  before: 'Old title',
  after: 'New title',
  ...overrides,
});

function cells() {
  return within(screen.getAllByRole('row')[1] ?? document.body).getAllByRole('cell');
}

describe('FieldDiff @SHL-FR-61', () => {
  it('renders a semantic table with a caption, column and row headers, and one row per field', () => {
    const { container } = render(
      <FieldDiff rows={[row(), row({ field: 'state', label: 'State' })]} className="custom" />,
    );
    expect(screen.getByRole('table', { name: 'Proposed field changes' })).toBeInTheDocument();
    expect(screen.getAllByRole('columnheader').map((cell) => cell.textContent)).toEqual([
      'Field',
      'Before',
      'After',
      'Source',
      'Confidence',
    ]);
    expect(screen.getAllByRole('row')).toHaveLength(3);
    expect(screen.getByRole('rowheader', { name: 'Title' })).toHaveAttribute('scope', 'row');
    expect(screen.getByRole('rowheader', { name: 'State' })).toBeInTheDocument();
    expect(container.firstChild).toHaveClass('custom');
  });

  it('accepts a custom accessible caption and no rows', () => {
    render(<FieldDiff rows={[]} caption="Company changes" />);
    expect(screen.getByRole('table', { name: 'Company changes' })).toBeInTheDocument();
    expect(screen.getAllByRole('row')).toHaveLength(1);
  });

  it('marks a changed value with signs, semantic shape and screen reader prefixes', () => {
    const { container } = render(<FieldDiff rows={[row()]} />);
    const removed = container.querySelector('del');
    const added = container.querySelector('ins');
    expect(removed).toHaveTextContent('− Old title');
    expect(added).toHaveTextContent('+ New title');
    expect(removed).toHaveClass('line-through');
    expect(added).toHaveClass('underline');
    expect(screen.getByText('removed:')).toHaveClass('sr-only');
    expect(screen.getByText('added:')).toHaveClass('sr-only');
    expect(removed?.querySelector('[aria-hidden="true"]')).toHaveTextContent('−');
    expect(added?.querySelector('[aria-hidden="true"]')).toHaveTextContent('+');
  });

  it('does not mark an unchanged value as added or removed', () => {
    const { container } = render(<FieldDiff rows={[row({ before: 'Same', after: 'Same' })]} />);
    expect(container.querySelector('del, ins')).toBeNull();
    expect(screen.getAllByText('Same')).toHaveLength(2);
  });

  it.each([
    { name: 'null', before: null },
    { name: 'undefined', before: undefined },
    { name: 'empty string', before: '' },
    { name: 'empty array', before: [] },
  ])('shows Empty without a removal for an empty before ($name)', ({ before }) => {
    const { container } = render(<FieldDiff rows={[row({ before })]} />);
    expect(screen.getByText('Empty')).toHaveClass('text-fg-3');
    expect(container.querySelector('del')).toBeNull();
    expect(container.querySelector('ins')).toHaveTextContent('New title');
  });

  it.each(['Initial suggestion', null])(
    'shows reviewer edits and the original proposal (%j)',
    (proposed) => {
      render(<FieldDiff rows={[row({ edited: true, proposed })]} />);
      expect(screen.getByText('Edited by reviewer')).toBeInTheDocument();
      expect(screen.getByText('Originally proposed:')).toBeInTheDocument();
      expect(screen.getByText(proposed ?? 'Empty')).toBeInTheDocument();
      expect(cells()[1]).toHaveTextContent('New title');
    },
  );

  it.each([
    ['text', 'Updated name', 'Updated name'],
    ['enum', 'active', 'active'],
    ['number', 12345.67, '12,345.67'],
    ['date', '2026-10-24', 'Oct 24, 2026'],
    ['date', '2026-10-24T12:30:00Z', 'Oct 24, 2026'],
    ['money', { amount: 1234.5, currency: 'USD' }, '$1,234.50'],
    ['money', { amount: '2500', currency: 'EUR' }, '€2,500.00'],
    ['people', ['user-maya', 'user-jo'], 'user-maya'],
    ['refs', ['T-205', 'C-8'], 'T-205'],
  ] as const)('formats %s (%j) by default', (value_type, after, expected) => {
    render(<FieldDiff rows={[row({ value_type, before: null, after })]} />);
    expect(cells()[1]).toHaveTextContent(expected);
    if (value_type === 'date')
      expect(screen.getByTitle(after as string)).toHaveTextContent(expected);
    if (value_type === 'people') expect(cells()[1]).toHaveTextContent('user-jo');
    if (value_type === 'refs') expect(cells()[1]).toHaveTextContent('C-8');
  });

  it('marks only list additions and removals, retaining matching items including duplicates', () => {
    const { container } = render(
      <FieldDiff
        rows={[
          row({ value_type: 'list', before: ['Keep', 'Drop', 3, 3], after: ['Keep', 'Add', 3] }),
        ]}
      />,
    );
    expect(Array.from(container.querySelectorAll('del')).map((node) => node.textContent)).toEqual([
      'removed: − Drop',
      'removed: − 3',
    ]);
    expect(container.querySelector('ins')).toHaveTextContent('added: + Add');
    for (const node of container.querySelectorAll('del, ins'))
      expect(node).not.toHaveTextContent('Keep');
    expect(screen.getAllByText('Keep')).toHaveLength(2);
  });

  it.each([
    ['text', { nested: '<b>literal</b>' }],
    ['enum', ['active']],
    ['number', '1250'],
    ['date', 'yesterday'],
    ['date', { year: 2026 }],
    ['money', { amount: 'bad', currency: 'USD' }],
    ['money', { amount: 5, currency: 'invalid' }],
    ['money', { amount: 5 }],
    ['list', ['valid', { invalid: true }]],
    ['people', [42]],
    ['refs', 'T-205'],
  ] as const)('uses monospace JSON for an unexpected %s shape: %j', (value_type, after) => {
    render(<FieldDiff rows={[row({ value_type, before: null, after })]} />);
    expect(screen.getByText(JSON.stringify(after))).toHaveClass('font-mono');
  });

  it('honours renderValue and falls back only for undefined, allowing a null override', () => {
    const renderValue = vi.fn((value: unknown, valueType: string) => {
      if (value === 'New title') return <b>Custom {valueType}</b>;
      if (value === 'Old title') return null;
      return undefined;
    });
    render(
      <FieldDiff
        rows={[
          row(),
          row({ field: 'count', label: 'Count', value_type: 'number', before: 0, after: 1000 }),
        ]}
        renderValue={renderValue}
      />,
    );
    expect(screen.getByText('Custom text')).toBeInTheDocument();
    expect(screen.queryByText('Old title')).not.toBeInTheDocument();
    expect(screen.getByText('1,000')).toBeInTheDocument();
    expect(renderValue).toHaveBeenCalledWith(1000, 'number');
  });

  it('renders people, value refs and source refs through the host callbacks', () => {
    const renderRef = vi.fn((ref: string) => <a href={`/r/${ref}`}>Ref {ref}</a>);
    const renderPerson = vi.fn((id: string) => <b>Person {id}</b>);
    render(
      <FieldDiff
        rows={[
          row({
            field: 'reviewers',
            label: 'Reviewers',
            value_type: 'people',
            before: ['maya'],
            after: ['jo'],
          }),
          row({
            field: 'tasks',
            label: 'Tasks',
            value_type: 'refs',
            before: [],
            after: ['T-205'],
            source: { label: 'Source note', ref: 'N-8' },
          }),
        ]}
        renderRef={renderRef}
        renderPerson={renderPerson}
      />,
    );
    expect(screen.getByText('Person maya')).toBeInTheDocument();
    expect(screen.getByText('Person jo')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Ref T-205' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Ref N-8' })).toBeInTheDocument();
  });

  it.each(['https://acme.example/about', 'http://acme.example:8080/about'])(
    'renders a safe source URL with its host: %s',
    (url) => {
      const { container } = render(
        <FieldDiff
          rows={[
            row({
              source: { label: 'Company site', url, ref: 'N-8', quote: 'A short quotation.' },
              confidence: 0.83,
            }),
          ]}
        />,
      );
      const link = screen.getByRole('link', { name: /Company site/ });
      expect(link).toHaveAttribute('href', url);
      expect(link).toHaveAttribute('target', '_blank');
      expect(link).toHaveAttribute('rel', 'noopener noreferrer nofollow');
      expect(cells()[2]).toHaveTextContent(`Company site · ${new URL(url).host}`);
      expect(screen.getByText('N-8')).toBeInTheDocument();
      expect(container.querySelector('blockquote')).toHaveTextContent('A short quotation.');
      expect(cells()[3]).toHaveTextContent('83%');
    },
  );

  it.each([
    'javascript:alert(1)',
    'data:text/html,bad',
    'mailto:maya@acme.example',
    '//acme.example',
    '/about',
    'not a URL',
  ])('keeps unsafe or invalid source URLs as plain text: %s', (url) => {
    render(<FieldDiff rows={[row({ source: { label: 'Company site', url } })]} />);
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(cells()[2]).toHaveTextContent('Company site');
    expect(cells()[2]).toHaveTextContent(url);
  });

  it('accepts absent and nullable source details', () => {
    render(
      <FieldDiff
        rows={[row({ source: { label: 'Agent evidence', url: null, ref: null, quote: null } })]}
      />,
    );
    expect(cells()[2]).toHaveTextContent('Agent evidence');
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it.each([null, undefined, -0.01, 1.01, Infinity, -Infinity, NaN])(
    'shows a dash for missing or invalid confidence: %s',
    (confidence) => {
      render(
        <FieldDiff
          rows={[row({ ...(confidence === undefined ? {} : { confidence }), source: null })]}
        />,
      );
      expect(cells()[2]).toHaveTextContent('—');
      expect(cells()[3]).toHaveTextContent('—');
    },
  );

  it.each([
    [0, '0%'],
    [1, '100%'],
  ])('formats confidence boundary %s', (confidence, expected) => {
    render(<FieldDiff rows={[row({ confidence })]} />);
    expect(cells()[3]).toHaveTextContent(expected);
  });

  it('renders untrusted values, labels and quotes only as text', () => {
    const injection = '<img src=x onerror=alert(1)>';
    const { container } = render(
      <FieldDiff
        rows={[
          row({
            label: injection,
            after: injection,
            source: { label: injection, quote: injection },
          }),
        ]}
      />,
    );
    expect(screen.getAllByText(injection)).toHaveLength(4);
    expect(container.querySelector('img, script')).toBeNull();
  });
});
