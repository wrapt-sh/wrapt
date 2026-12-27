import { describe, expect, it } from 'vitest';
import {
  canRecordAccess,
  costText,
  daysUntil,
  expiryState,
  gaveSummary,
  gotSummary,
  groupByStage,
  hostPath,
  partnerCompose,
  partnerReturnTo,
  reachText,
  trafficText,
} from './partners-model';
import {
  PARTNER_STAGES,
  PARTNER_STAGE_LABEL,
  type Partner,
  type PartnerAccess,
  type PartnerDeliverable,
  type PartnerStage,
} from './types';

const access = (over: Partial<PartnerAccess> = {}): PartnerAccess => ({
  kind: 'trial',
  granted_at: '2026-10-05',
  expires_at: '2026-12-04',
  length_days: 60,
  note: '',
  workspace: 'Commit Notes trial',
  ...over,
});

const deliverable = (over: Partial<PartnerDeliverable> = {}): PartnerDeliverable => ({
  id: '0198c000-0000-7000-8000-000000000001',
  kind: 'review',
  title: 'Review post',
  status: 'planned',
  due: null,
  published_on: null,
  url: null,
  ...over,
});

const partner = (over: Partial<Partner> = {}): Partner => ({
  id: '0198c000-0000-7000-8000-0000000000a1',
  version: 1,
  campaign_key: 'MC-1',
  person: { key: 'P-31', name: 'Ravi Menon' },
  company: null,
  outlet: 'Commit Notes',
  outlet_url: 'https://commitnotes.example',
  stage: 'researching',
  stage_since: '2026-10-01',
  access: null,
  access_proposal: null,
  deliverables: [],
  reach: null,
  fee: null,
  value_given: null,
  cost: [],
  link: null,
  traffic: null,
  leads: 0,
  notes: '',
  feedback_count: 0,
  created_at: '2026-10-01T09:00:00Z',
  updated_at: '2026-10-01T09:00:00Z',
  ...over,
});

describe('the stages', () => {
  it('run in the mockup order with its labels, declined last', () => {
    expect(PARTNER_STAGES).toEqual([
      'researching',
      'contacted',
      'replied',
      'access_granted',
      'review_published',
      'followed_up',
      'declined',
    ]);
    expect(PARTNER_STAGES.map((s) => PARTNER_STAGE_LABEL[s])).toEqual([
      'Researching',
      'Contacted',
      'Replied',
      'Access granted',
      'Review published',
      'Followed up',
      'Declined',
    ]);
  });
});

describe('groupByStage', () => {
  it('returns every stage in order, with the partners of each and empty columns kept', () => {
    const rows = [
      partner({ id: 'a', stage: 'replied' }),
      partner({ id: 'b', stage: 'researching' }),
      partner({ id: 'c', stage: 'replied' }),
    ];
    const groups = groupByStage(rows);
    expect(groups.map((g) => g.stage)).toEqual([...PARTNER_STAGES]);
    expect(groups.find((g) => g.stage === 'replied')?.items.map((p) => p.id)).toEqual(['a', 'c']);
    expect(groups.find((g) => g.stage === 'declined')?.items).toEqual([]);
    expect(groups[0]?.label).toBe('Researching');
  });

  it('answers empty columns for no partners', () => {
    expect(groupByStage([]).every((g) => g.items.length === 0)).toBe(true);
  });
});

describe('gaveSummary', () => {
  it('says Not yet without access', () => {
    expect(gaveSummary(partner())).toBe('Not yet');
  });

  it('names the trial length and the expiry', () => {
    expect(gaveSummary(partner({ access: access() }))).toBe('60-day trial, expires Dec 4');
  });

  it('reads a trial without a length, a free plan and other access', () => {
    expect(gaveSummary(partner({ access: access({ length_days: null }) }))).toBe(
      'Trial, expires Dec 4',
    );
    expect(gaveSummary(partner({ access: access({ kind: 'free_plan', expires_at: null }) }))).toBe(
      'Free plan',
    );
    expect(gaveSummary(partner({ access: access({ kind: 'other' }) }))).toBe(
      'Access, expires Dec 4',
    );
  });
});

describe('gotSummary', () => {
  it('says None yet without deliverables, and ignores dropped ones', () => {
    expect(gotSummary(partner())).toBe('None yet');
    expect(gotSummary(partner({ deliverables: [deliverable({ status: 'dropped' })] }))).toBe(
      'None yet',
    );
  });

  it('gives the published address and date', () => {
    const published = deliverable({
      status: 'published',
      url: 'https://commitnotes.example/reviews/acme',
      published_on: '2026-10-11',
    });
    expect(gotSummary(partner({ deliverables: [published] }))).toBe(
      'Review at commitnotes.example/reviews/acme, published Oct 11',
    );
  });

  it('gives a promise with its due date and joins several lines', () => {
    const rows = [
      deliverable({ status: 'published', published_on: '2026-10-11' }),
      deliverable({ id: 'x', kind: 'post', due: '2026-10-28' }),
      deliverable({ id: 'y', kind: 'other', title: 'Podcast mention' }),
    ];
    expect(gotSummary(partner({ deliverables: rows }))).toBe(
      'Review, published Oct 11; Post promised by Oct 28; Podcast mention promised',
    );
  });
});

describe('costText', () => {
  it('lists each currency and never converts', () => {
    expect(
      costText([
        { amount_minor: 60000, currency: 'USD' },
        { amount_minor: 8000, currency: 'EUR' },
      ]),
    ).toBe('$600 + €80');
  });

  it('is a dash for no cost, never a zero', () => {
    expect(costText([])).toBe('–');
  });
});

describe('expiryState', () => {
  const today = '2026-11-20';
  const at = (expires_at: string | null) => partner({ access: access({ expires_at }) });

  it('is none without access or without an expiry', () => {
    expect(expiryState(partner(), today)).toBe('none');
    expect(expiryState(at(null), today)).toBe('none');
  });

  it('is ok beyond 14 days', () => {
    expect(expiryState(at('2026-12-05'), today)).toBe('ok');
  });

  it('is soon at 14 days, and on the day itself', () => {
    expect(expiryState(at('2026-12-04'), today)).toBe('soon');
    expect(expiryState(at('2026-11-20'), today)).toBe('soon');
  });

  it('is expired the day after', () => {
    expect(expiryState(at('2026-11-19'), today)).toBe('expired');
  });

  it('counts days across a month end', () => {
    expect(daysUntil('2026-12-04', '2026-11-20')).toBe(14);
    expect(daysUntil('2026-11-19', '2026-11-20')).toBe(-1);
  });
});

describe('trafficText', () => {
  it('says No traffic yet without a traffic record', () => {
    expect(trafficText(partner())).toBe('No traffic yet');
  });

  it('shows visits and says sign-ups are not available, never a zero', () => {
    const text = trafficText(
      partner({ traffic: { visits: 1180, signups: null, data_through: '2026-10-19T00:00:00Z' } }),
    );
    expect(text).toBe('1,180 visits · Sign-ups: not available yet');
    expect(text).not.toMatch(/\b0\b/);
  });

  it('keeps unknown visits unknown', () => {
    const traffic = { visits: null, signups: null, data_through: null };
    expect(trafficText(partner({ traffic }))).toBe(
      'Visits: not known yet · Sign-ups: not available yet',
    );
  });

  it('shows a sign-up count once the server sends one', () => {
    expect(trafficText(partner({ traffic: { visits: 10, signups: 3, data_through: null } }))).toBe(
      '10 visits · 3 sign-ups',
    );
  });
});

describe('reachText', () => {
  it('reads the audience or says it is unknown', () => {
    expect(reachText(partner())).toBe('Reach unknown');
    expect(
      reachText(partner({ reach: { audience: 12400, as_of: '2026-10-01', source: 'Newsletter' } })),
    ).toBe('12,400 readers');
  });
});

describe('hostPath', () => {
  it('drops the scheme and a trailing slash; other text stays', () => {
    expect(hostPath('https://refactorweekly.example/p/reports-without-spreadsheets/')).toBe(
      'refactorweekly.example/p/reports-without-spreadsheets',
    );
    expect(hostPath('https://prclub.example/')).toBe('prclub.example');
    expect(hostPath('not a url')).toBe('not a url');
  });
});

describe('canRecordAccess', () => {
  it('is open at every stage but declined', () => {
    const open = PARTNER_STAGES.filter((s: PartnerStage) => canRecordAccess(s));
    expect(open).toEqual(PARTNER_STAGES.filter((s) => s !== 'declined'));
    expect(canRecordAccess('declined')).toBe(false);
  });
});

describe('the email prefill of a partner', () => {
  it('addresses nobody, tags the outlet and names the campaign and the partner', () => {
    expect(partnerCompose({ name: 'Dev-tool bloggers' }, partner())).toEqual({
      to: [],
      srcLabel: 'From Dev-tool bloggers, partner Ravi Menon',
      ctx: 'Commit Notes',
      subject: '',
    });
  });

  it('suggests the review follow-up only when a review deliverable exists', () => {
    expect(partnerCompose({ name: 'C' }, partner({ deliverables: [deliverable()] })).subject).toBe(
      'Following up on your Commit Notes review',
    );
  });

  it('returns to the Partners tab with the partner selected', () => {
    expect(partnerReturnTo('/campaigns/MC-1', 'p 1')).toBe(
      '/campaigns/MC-1?tab=partners&partner=p%201',
    );
  });
});
