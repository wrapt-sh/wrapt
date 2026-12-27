import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { PlanSections, parseSections } from './PlanSections';

describe('parseSections (CM5 A9)', () => {
  it('reads heading and body entries and drops anything else', () => {
    expect(
      parseSections([{ heading: 'X', body: 'y' }, { body: 'only body' }, 'text', null, 4]),
    ).toEqual([
      { heading: 'X', body: 'y' },
      { heading: '', body: 'only body' },
    ]);
    expect(parseSections('nope')).toBeNull();
  });
});

describe('PlanSections', () => {
  it('renders each sections field as a titled section with its entries', () => {
    render(
      <PlanSections
        fields={[
          {
            label: 'Channels',
            value_type: 'sections',
            value: [{ heading: 'Newsletters', body: 'Two sends in week one' }],
          },
          {
            label: 'Messages',
            value_type: 'sections',
            value: [{ heading: '', body: 'Ship reports that update themselves' }],
          },
        ]}
      />,
    );
    const region = screen.getByRole('region', { name: 'Campaign plan' });
    const channels = within(region).getByRole('region', { name: 'Channels' });
    expect(within(channels).getByText('Newsletters')).toBeVisible();
    expect(within(channels).getByText('Two sends in week one')).toBeVisible();
    const messages = within(region).getByRole('region', { name: 'Messages' });
    expect(within(messages).getByText('Ship reports that update themselves')).toBeVisible();
  });

  it('shows a dash for a section with no entries and the raw text for a malformed value', () => {
    render(
      <PlanSections
        fields={[
          { label: 'Links', value_type: 'sections', value: [] },
          { label: 'Tasks', value_type: 'sections', value: 'plain text' },
        ]}
      />,
    );
    expect(within(screen.getByRole('region', { name: 'Links' })).getByText('None')).toBeVisible();
    expect(
      within(screen.getByRole('region', { name: 'Tasks' })).getByText('plain text'),
    ).toBeVisible();
  });
});
