import { describe, expect, it } from 'vitest';
import type { PartnerEvent } from '../types';
import { eventText } from './partner-events';

const event = (over: Partial<PartnerEvent>): PartnerEvent => ({
  id: 'e-1',
  kind: 'created',
  at: '2026-10-14T09:00:00Z',
  actor: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
  by_agent: false,
  detail: '',
  from_stage: null,
  to_stage: null,
  ...over,
});

describe('eventText', () => {
  it('words a sent mail with the partner and the subject', () => {
    expect(eventText(event({ kind: 'mail_sent', detail: 'Hello again' }), 'Ravi Menon')).toBe(
      'Mail sent to Ravi Menon: Hello again',
    );
  });

  it('words a sent mail without the partner name or subject', () => {
    expect(eventText(event({ kind: 'mail_sent' }))).toBe('Mail sent');
  });

  it('keeps the other kinds as they were', () => {
    expect(eventText(event({ kind: 'feedback', detail: 'Recorded feedback' }), 'Ravi Menon')).toBe(
      'Added feedback: Recorded feedback',
    );
  });
});
