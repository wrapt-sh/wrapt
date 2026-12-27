import { render as renderView, type RenderOptions } from '@testing-library/react';
import type { ReactNode } from 'react';
import { TaskPeopleProvider } from './story-people';
import { fireEvent, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import type { FieldDefDto, Json } from '../types';
import { DetailsFields, validateDetails } from './DetailsFields';

const field = (
  key: string,
  type: string,
  position: number,
  options: FieldDefDto['options'] = {},
): FieldDefDto => ({
  id: key,
  entity_type: 'task',
  key,
  label: key,
  type,
  position,
  options,
  required: false,
  rule: {},
  archived_at: null,
});
const fields = [
  { ...field('Text', 'text', 0, { max_len: 12, max_lines: 2 }), required: true },
  field('Number', 'number', 1, { min: 0, max: 10 }),
  field('Choice', 'select', 2, { choices: ['yes', 'no'] }),
  field('Many', 'multi_select', 3, { choices: ['web', 'api'], allow_other: true }),
  field('Date', 'date', 4),
  field('URL', 'url', 5),
  field('Check', 'checkbox', 6),
  field('User', 'user', 7),
  field('Reference', 'ref', 8, { prefixes: ['T'] }),
  field('Conditional', 'text', 9, { visible_if: { field: 'Choice', in: ['yes'] } }),
];

function Demo() {
  const [values, setValues] = useState<Record<string, Json>>({});
  return (
    <>
      <DetailsFields
        fields={fields.toReversed()}
        values={values}
        onChange={(key, value) => {
          setValues((current) => ({ ...current, [key]: value }));
        }}
        viewer={{ id: 'person-1', name: 'Maya Vale' }}
        seen={['person-2']}
        errors={{ '/custom/Number': 'Use a positive number.' }}
      />
      <output aria-label="Values">{JSON.stringify(values)}</output>
    </>
  );
}

describe('Generic Details fields (B6, D13)', () => {
  it('handles arbitrary JSON options without assuming a field-options object (H1)', () => {
    render(
      <DetailsFields
        fields={[
          field('Untyped', 'text', 0, null),
          field('Choice', 'select', 1, { choices: 'unexpected' }),
        ]}
        values={{}}
        onChange={() => undefined}
        viewer={{ id: 'person-1', name: 'Maya Vale' }}
      />,
    );
    expect(screen.getByRole('textbox', { name: 'Untyped' })).toBeVisible();
    expect(screen.getByRole('combobox', { name: 'Choice' })).toBeVisible();
    expect(validateDetails([field('Untyped', 'text', 0, null)], { Untyped: 'A value' })).toEqual(
      {},
    );
  });
  it('orders definitions and renders every supported kind, required marks, constraints and pointer errors', () => {
    const { container } = render(<Demo />);
    expect(
      [...container.querySelectorAll('[data-detail-field]')].map((e) =>
        e.getAttribute('data-detail-field'),
      ),
    ).toEqual(fields.slice(0, 9).map((f) => f.key));
    expect(screen.getByLabelText('Text', { exact: false })).toBeRequired();
    expect(screen.getByLabelText('Text', { exact: false })).toHaveAttribute('maxlength', '12');
    expect(screen.getByRole('spinbutton', { name: 'Number' })).toHaveAttribute('step', 'any');
    expect(screen.getByRole('spinbutton', { name: 'Number' })).toHaveAccessibleDescription(
      'Use a positive number.',
    );
    expect(screen.getByLabelText('Date')).toHaveAttribute('type', 'date');
    expect(screen.getByLabelText('URL')).toHaveAttribute('type', 'url');
    expect(screen.getByRole('checkbox', { name: 'Check' })).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'User' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Reference' })).toHaveAttribute(
      'placeholder',
      'T-…',
    );
    expect(screen.queryByRole('textbox', { name: 'Conditional' })).toBeNull();
  });

  it('edits decimal numbers, checkboxes and multi-select other values', async () => {
    const user = userEvent.setup();
    render(<Demo />);
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Number' }), {
      target: { value: '1.25' },
    });
    await user.click(screen.getByRole('checkbox', { name: 'Check' }));
    await user.click(screen.getByRole('checkbox', { name: 'web' }));
    await user.type(screen.getByRole('textbox', { name: 'Other Many' }), 'worker');
    await user.click(screen.getByRole('button', { name: 'Add Many' }));
    expect(screen.getByRole('status', { name: 'Values' })).toHaveTextContent('"Number":1.25');
    expect(screen.getByRole('status', { name: 'Values' })).toHaveTextContent(
      '"Many":["web","worker"]',
    );
    expect(screen.getByRole('status', { name: 'Values' })).toHaveTextContent('"Check":true');
  });

  it('validates required, max lines, numeric bounds and conditional fields', () => {
    expect(validateDetails(fields, {})).toMatchObject({
      '/custom/Text': 'This field is required.',
    });
    expect(validateDetails(fields, { Text: 'a\nb\nc', Number: 12 })).toMatchObject({
      '/custom/Text': 'Use at most 2 lines.',
      '/custom/Number': 'Use a number at most 10.',
    });
    expect(validateDetails(fields, { Text: 'a', Number: 1.25 })).toEqual({});
    expect(
      validateDetails(
        [
          {
            ...field('Hidden', 'text', 0, { visible_if: { field: 'Choice', in: ['yes'] } }),
            required: true,
          },
        ],
        {},
      ),
    ).toEqual({});
  });
});

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}
