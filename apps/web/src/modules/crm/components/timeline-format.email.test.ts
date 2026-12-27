import { describe, expect, it } from 'vitest';
import { describeEmail, describeItem, emailLine } from './timeline-format';

const when = 'Oct 26';
const item = (payload: unknown) => ({ kind: 'email.sent', payload });

describe('describeItem for email.sent', () => {
  it('uses the email glyph and the subject', () => {
    expect(describeItem(item({ subject: 'Hello' }))).toEqual({ glyph: 'email', label: 'Hello' });
  });
});

describe('describeEmail', () => {
  it('names the sender, the recipients and cc, and the source', () => {
    const d = describeEmail(
      item({
        sender: { user_key: 'tom', name: 'Tom Becker' },
        subject: 'Next steps',
        to_names: ['Jonas Weber', 'Lea Moreau'],
        cc_names: ['Sam Okafor'],
        source: { kind: 'meeting', ref: 'M-43' },
      }),
    );
    expect(d).toMatchObject({
      sender: 'Tom Becker',
      redacted: false,
      subject: 'Next steps',
      recipients: 'to Jonas Weber, Lea Moreau, cc Sam Okafor',
      source: { text: 'From meeting', ref: 'M-43' },
    });
    expect(emailLine(d, when)).toBe(
      'Tom Becker to Jonas Weber, Lea Moreau, cc Sam Okafor · Oct 26',
    );
  });

  it('leaves cc out when there is none', () => {
    const d = describeEmail(
      item({
        sender: { name: 'Tom Becker' },
        subject: 'Hi',
        to_names: ['Jonas Weber'],
        cc_names: [],
      }),
    );
    expect(emailLine(d, when)).toBe('Tom Becker to Jonas Weber · Oct 26');
  });

  const UUID = 'b3a1c0de-0000-7000-8000-000000000001';
  it.each([
    [
      { kind: 'loop_run', ref: 'L-9' },
      { text: 'Drafted by Loop run', ref: 'L-9' },
    ],
    [
      { kind: 'loop_run', ref: 'L-9/run-14' },
      { text: 'Drafted by Loop run', ref: 'L-9/run-14' },
    ],
    [
      { kind: 'meeting', ref: 'M-43' },
      { text: 'From meeting', ref: 'M-43' },
    ],
    [
      { kind: 'proposal', ref: 'PC-7' },
      { text: 'From proposal', ref: 'PC-7' },
    ],
    [
      { kind: 'partner', ref: UUID, label: 'Ravi Menon', campaign_ref: 'MC-3' },
      {
        text: 'From partner',
        label: 'Ravi Menon',
        href: `/campaigns/MC-3?tab=partners&partner=${UUID}`,
      },
    ],
    [
      { kind: 'campaign_partner', ref: UUID, campaign_ref: 'MC-3' },
      {
        text: 'From partner',
        label: 'partner',
        href: `/campaigns/MC-3?tab=partners&partner=${UUID}`,
      },
    ],
    [
      { kind: 'partner', ref: UUID, label: 'Ravi Menon' },
      { text: 'From partner', label: 'Ravi Menon' },
    ],
    [
      { kind: 'crm_person', ref: 'P-12' },
      { text: 'From person', ref: 'P-12' },
    ],
    [
      { kind: 'crm_company', ref: 'C-4' },
      { text: 'From company', ref: 'C-4' },
    ],
    [{ kind: 'hand' }, { text: 'By hand' }],
  ])('words the source %j', (source, expected) => {
    const described = describeEmail(item({ sender: { name: 'Tom' }, subject: 'x', source })).source;
    expect(described).toEqual(expected);
    expect(JSON.stringify(described)).not.toContain(`"ref":"${UUID}"`);
  });

  it('takes the subject as optional: an item without one has no subject and keeps the rest', () => {
    const d = describeEmail(
      item({ sender: { user_key: 'tom', name: 'Tom' }, to_names: ['Jonas Weber'], cc_names: [] }),
    );
    expect(d.subject).toBeUndefined();
    expect(d).toMatchObject({ sender: 'Tom', redacted: false, recipients: 'to Jonas Weber' });
  });

  it('keeps only the sender of a redacted item', () => {
    const d = describeEmail(
      item({ sender: { user_key: 'tom', name: 'Tom Becker' }, redacted: true, subject: 'secret' }),
    );
    expect(d).toEqual({ sender: 'Tom Becker', redacted: true });
    expect(emailLine(d, when)).toBe('Email sent by Tom Becker, Oct 26');
  });

  it('falls back to "Someone" when the payload names no sender', () => {
    expect(describeEmail(item({ redacted: true })).sender).toBe('Someone');
  });
});
