import { describe, expect, it } from 'vitest';
import {
  blankHoldoutForm,
  experimentLinked,
  holdoutSummary,
  liftUnavailableText,
  parseAbKey,
  parseHoldoutForm,
  signedPercent,
} from './holdout-model';
import type { Experiment } from './types';

describe('signedPercent', () => {
  it('prints a sign and one decimal, with a real minus', () => {
    expect(signedPercent(0.09)).toBe('+9.0%');
    expect(signedPercent(0)).toBe('+0.0%');
    expect(signedPercent(-0.034)).toBe('−3.4%');
    expect(signedPercent(0.1234, 2)).toBe('+12.34%');
  });
});

describe('blankHoldoutForm', () => {
  it('starts at the mockup defaults: 10 percent for 30 days, the campaign audience', () => {
    expect(blankHoldoutForm('Developers')).toEqual({
      audience: 'Developers',
      size: '10',
      days: '30',
      note: '',
    });
  });
});

describe('parseHoldoutForm', () => {
  const form = { audience: ' Free users ', size: '10', days: '30', note: ' Random ' };

  it('trims and returns the holdout', () => {
    expect(parseHoldoutForm(form)).toEqual({
      ok: true,
      value: { audience: 'Free users', size_pct: 10, duration_days: 30, note: 'Random' },
    });
  });

  it('sends a blank note as null', () => {
    expect(parseHoldoutForm({ ...form, note: '  ' })).toMatchObject({
      ok: true,
      value: { note: null },
    });
  });

  it('needs an audience of 1 to 500 characters', () => {
    expect(parseHoldoutForm({ ...form, audience: '  ' })).toMatchObject({ ok: false });
    expect(parseHoldoutForm({ ...form, audience: 'a'.repeat(501) })).toMatchObject({ ok: false });
    expect(parseHoldoutForm({ ...form, audience: 'a'.repeat(500) })).toMatchObject({ ok: true });
  });

  it('keeps the size to whole percents from 1 to 50', () => {
    for (const size of ['0', '51', '2.5', '', 'x'])
      expect(parseHoldoutForm({ ...form, size })).toMatchObject({ ok: false });
    for (const size of ['1', '50'])
      expect(parseHoldoutForm({ ...form, size })).toMatchObject({ ok: true });
  });

  it('keeps the duration to whole days from 1 to 365', () => {
    for (const days of ['0', '366', '1.5', '', 'x'])
      expect(parseHoldoutForm({ ...form, days })).toMatchObject({ ok: false });
    for (const days of ['1', '365'])
      expect(parseHoldoutForm({ ...form, days })).toMatchObject({ ok: true });
  });

  it('says which field is wrong', () => {
    const bad = parseHoldoutForm({ ...form, size: '60' });
    expect(bad).toEqual({ ok: false, error: 'Size is a whole number of percent from 1 to 50.' });
  });
});

describe('parseAbKey', () => {
  it('accepts AB-n in any case and returns the upper-case key', () => {
    expect(parseAbKey(' ab-13 ')).toBe('AB-13');
    expect(parseAbKey('AB-1')).toBe('AB-1');
  });
  it('refuses anything else', () => {
    for (const text of ['', 'AB-', 'AB-x', 'T-3', '13', 'AB-1 2'])
      expect(parseAbKey(text)).toBeNull();
  });
});

describe('experimentLinked and holdoutSummary', () => {
  const none: Experiment = { ab: null, holdout: null, lift: null, lift_unavailable: null };
  const holdout = { audience: 'Free users', size_pct: 10, duration_days: 30, note: null };

  it('is linked with a visible test or a holdout', () => {
    expect(experimentLinked(none)).toBe(false);
    expect(experimentLinked({ ...none, holdout })).toBe(true);
    expect(
      experimentLinked({
        ...none,
        ab: { key: 'AB-13', title: 'T', status: 'running', url: '/ab/AB-13' },
      }),
    ).toBe(true);
  });

  it('summarises the holdout as the mockup does', () => {
    expect(holdoutSummary(holdout)).toBe('Free users · 10% held out for 30 days');
    expect(holdoutSummary({ ...holdout, note: 'Random' })).toBe(
      'Free users · 10% held out for 30 days · Random',
    );
    expect(holdoutSummary({ ...holdout, duration_days: 1 })).toBe(
      'Free users · 10% held out for 1 day',
    );
  });
});

describe('liftUnavailableText', () => {
  it('names each withholding reason in words', () => {
    expect(liftUnavailableText('srm')).toMatch(/sample ratio mismatch/i);
    expect(liftUnavailableText('multiple_treatments')).toMatch(/more than one treatment/i);
    expect(liftUnavailableText('no_primary_metric')).toMatch(/no primary metric/i);
    expect(liftUnavailableText('no_results')).toMatch(/no results yet/i);
  });

  it('keeps the generic line when the server gives no reason', () => {
    expect(liftUnavailableText(null)).toMatch(/not produced a result/i);
  });
});
