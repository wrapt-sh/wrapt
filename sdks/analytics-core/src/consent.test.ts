import { describe, expect, it } from 'vitest';
import {
  decodeConsentCookie,
  encodeConsentCookie,
  mayIssueVisitorId,
  mayUseDevice,
  maySend,
  wireConsent,
  type CollectionMode,
  type Choice,
} from './consent.ts';

const modes: CollectionMode[] = ['consent_required', 'exempt_measurement', 'full'];
const states: [string, boolean | undefined][] = [
  ['granted', true],
  ['denied', false],
  ['undecided', undefined],
];

describe('maySend truth table', () => {
  const expected: Record<CollectionMode, Record<string, boolean>> = {
    consent_required: { granted: true, denied: false, undecided: false },
    exempt_measurement: { granted: true, denied: false, undecided: true },
    full: { granted: true, denied: false, undecided: true },
  };
  for (const mode of modes) {
    for (const [label, analytics] of states) {
      it(`${mode} / ${label}`, () => {
        const choice: Choice = analytics === undefined ? {} : { analytics };
        expect(maySend(mode, choice)).toBe(expected[mode][label]);
      });
    }
  }
});

describe('mayUseDevice (issuer rule) truth table', () => {
  const expected: Record<CollectionMode, Record<string, boolean>> = {
    consent_required: { granted: true, denied: false, undecided: false },
    exempt_measurement: { granted: true, denied: false, undecided: false },
    full: { granted: true, denied: false, undecided: true },
  };
  for (const mode of modes) {
    for (const [label, analytics] of states) {
      it(`${mode} / ${label}`, () => {
        const choice: Choice = analytics === undefined ? {} : { analytics };
        expect(mayUseDevice(mode, choice)).toBe(expected[mode][label]);
      });
    }
  }
});

describe('mayIssueVisitorId', () => {
  it('follows the same rule over the consent mirror', () => {
    expect(mayIssueVisitorId('consent_required', undefined)).toBe(false);
    expect(mayIssueVisitorId('consent_required', { analytics: true })).toBe(true);
    expect(mayIssueVisitorId('consent_required', { analytics: false })).toBe(false);
    expect(mayIssueVisitorId('exempt_measurement', undefined)).toBe(false);
    expect(mayIssueVisitorId('exempt_measurement', { analytics: true })).toBe(true);
    expect(mayIssueVisitorId('full', undefined)).toBe(true);
    expect(mayIssueVisitorId('full', {})).toBe(true);
    expect(mayIssueVisitorId('full', { analytics: false })).toBe(false);
  });
});

describe('wireConsent', () => {
  it('maps analytics by mode and decision', () => {
    expect(wireConsent('full', {}).analytics).toBe('not_required');
    expect(wireConsent('exempt_measurement', {}).analytics).toBe('exempt');
    expect(wireConsent('consent_required', {}).analytics).toBe('unknown');
    for (const m of modes) {
      expect(wireConsent(m, { analytics: true }).analytics).toBe('granted');
      expect(wireConsent(m, { analytics: false }).analytics).toBe('denied');
    }
  });

  it('maps ad signals and defaults to unknown', () => {
    expect(wireConsent('full', {})).toEqual({
      analytics: 'not_required',
      ad_storage: 'unknown',
      ad_user_data: 'unknown',
      ad_personalization: 'unknown',
    });
    expect(
      wireConsent('full', { ad_storage: true, ad_user_data: false, ad_personalization: true }),
    ).toMatchObject({
      ad_storage: 'granted',
      ad_user_data: 'denied',
      ad_personalization: 'granted',
    });
  });

  it('forces ad signals to denied under GPC, whatever was chosen', () => {
    const w = wireConsent(
      'full',
      { analytics: true, ad_storage: true, ad_user_data: true, ad_personalization: true },
      { gpc: true },
    );
    expect(w).toEqual({
      analytics: 'granted',
      ad_storage: 'denied',
      ad_user_data: 'denied',
      ad_personalization: 'denied',
    });
    expect(wireConsent('consent_required', {}, { gpc: true }).ad_storage).toBe('denied');
    expect(wireConsent('full', {}, { gpc: false }).ad_storage).toBe('unknown');
  });
});

describe('consent cookie codec', () => {
  it('encodes in the ADR-0068 format', () => {
    expect(
      encodeConsentCookie(
        { analytics: true, ad_storage: false, ad_user_data: false, ad_personalization: false },
        3,
      ),
    ).toBe('a=1;as=0;aud=0;ap=0;v=3');
  });

  it('omits undecided fields and round-trips', () => {
    const enc = encodeConsentCookie({ analytics: false }, 12);
    expect(enc).toBe('a=0;v=12');
    expect(decodeConsentCookie(enc)).toEqual({ choice: { analytics: false }, version: 12 });
    const full: Choice = {
      analytics: true,
      ad_storage: true,
      ad_user_data: false,
      ad_personalization: true,
    };
    expect(decodeConsentCookie(encodeConsentCookie(full, 7))).toEqual({ choice: full, version: 7 });
  });

  it('round-trips ad-only choices with analytics left undecided', () => {
    const adOnly: Choice = { ad_user_data: true };
    expect(encodeConsentCookie(adOnly, 4)).toBe('aud=1;v=4');
    expect(decodeConsentCookie(encodeConsentCookie(adOnly, 4))).toEqual({
      choice: adOnly,
      version: 4,
    });
    const mixed: Choice = { ad_storage: false, ad_personalization: true };
    const back = decodeConsentCookie(encodeConsentCookie(mixed, 9));
    expect(back).toEqual({ choice: mixed, version: 9 });
    expect(back?.choice.analytics).toBeUndefined();
  });

  it('treats malformed or empty input as no decision', () => {
    for (const bad of [
      undefined,
      null,
      '',
      'garbage',
      'a=2;v=1',
      'a=1',
      'v=1',
      'a=1;v=x',
      'a=1;v=-1',
      'a=1;v=1.5',
      ';;;',
      'a=1;as=9;v=1',
      '=1;v=1',
    ]) {
      expect(decodeConsentCookie(bad)).toBeUndefined();
    }
  });

  it('ignores unknown keys and tolerates whitespace and URL encoding', () => {
    expect(decodeConsentCookie('a=1; x=5 ;v=2')).toEqual({
      choice: { analytics: true },
      version: 2,
    });
    expect(decodeConsentCookie('a%3D1%3Bv%3D2')).toEqual({
      choice: { analytics: true },
      version: 2,
    });
  });

  it('rejects non-integer versions on encode', () => {
    expect(() => encodeConsentCookie({ analytics: true }, -1)).toThrow();
    expect(() => encodeConsentCookie({ analytics: true }, 1.2)).toThrow();
  });
});
