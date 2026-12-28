import { describe, expect, it } from 'vitest';
import { waitsLine } from './consent';

describe('waitsLine', () => {
  it('says what the rules of a new app do, with the exception of France', () => {
    expect(
      waitsLine({
        default_mode: 'full',
        modes: {
          CH: 'consent_required',
          EEA: 'consent_required',
          FR: 'exempt_measurement',
          UK: 'consent_required',
        },
      }),
    ).toBe(
      'In Europe, the UK and Switzerland the browser waits for this call. In France it counts without cookies until then. Elsewhere it counts at once.',
    );
  });

  it('is short when everybody is asked', () => {
    const all = 'The browser sends nothing before this call.';
    expect(waitsLine({ default_mode: 'consent_required', modes: {} })).toBe(all);
    expect(
      waitsLine({ default_mode: 'consent_required', modes: { EEA: 'consent_required' } }),
    ).toBe(all);
  });

  it('follows rules that somebody wrote', () => {
    expect(
      waitsLine({
        default_mode: 'exempt_measurement',
        modes: { DE: 'consent_required', BR: 'full', JP: 'exempt_measurement' },
      }),
    ).toBe(
      'In Germany the browser waits for this call. In Brazil it counts at once. In Japan and elsewhere it counts without cookies until then.',
    );
    expect(
      waitsLine({
        default_mode: 'consent_required',
        modes: { FR: 'exempt_measurement', US: 'full' },
      }),
    ).toBe(
      'In France the browser counts without cookies until this call. In the US it counts at once. Elsewhere it waits for this call.',
    );
  });

  it('takes a part of a country for all of it: a table of countries cannot tell them apart', () => {
    expect(
      waitsLine({ default_mode: 'full', modes: { 'US-CA': 'consent_required', US: 'full' } }),
    ).toBe('In the US the browser waits for this call. Elsewhere it counts at once.');
    // Nor does a milder rule for a part make the whole country milder.
    expect(waitsLine({ default_mode: 'consent_required', modes: { 'US-NY': 'full' } })).toBe(
      'The browser sends nothing before this call.',
    );
  });
});
