import { afterEach, describe, expect, it } from 'vitest';
import { UUID_RE, type Message } from '@wrapt/analytics-core';
import { makeRig, type Rig } from '../testing.ts';
import { createForms } from './forms.ts';

const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
type Mode = 'consent_required' | 'exempt_measurement' | 'full';

let rig: Rig | undefined;
let stop: (() => void) | undefined;
afterEach(() => {
  stop?.();
  stop = undefined;
  rig?.dispose();
  rig = undefined;
  document.body.innerHTML = '';
});
document.addEventListener('submit', (e) => {
  e.preventDefault();
});

function setup(mode: Mode, cookies: Record<string, string> = {}): Rig {
  rig = makeRig({ policy: { mode, version: 4 }, cookies });
  const mod = createForms();
  stop = () => {
    mod.dispose();
  };
  rig.hx.use(mod);
  return rig;
}

function submit(id: string): void {
  document
    .getElementById(id)
    ?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
}

const FORM = (extra = '', attrs = 'data-hx-identify') => `
  <form id="lead" ${attrs}>
    <input type="email" name="work_email" value="jane@acme.example">
    <input name="full_name" value="Jane Doe">
    <input name="company" value="Acme">
    <input type="password" name="password" value="hunter2-secret">
    ${extra}
  </form>`;

const CHECKBOX = (checked: boolean) =>
  `<input type="checkbox" data-hx-consent ${checked ? 'checked' : ''}>`;

describe('forms: trait extraction (full mode, normal gate)', () => {
  it('identifies with email, name and company from type/name attributes', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML = FORM();
    submit('lead');
    await r.hx.flush();
    const ids = r.messages().filter((m) => m.type === 'identify');
    expect(ids).toHaveLength(1);
    expect(ids[0]).toMatchObject({
      anonymousId: ID,
      traits: { email: 'jane@acme.example', name: 'Jane Doe', company: 'Acme' },
    });
    expect(ids[0]?.userId).toBeUndefined();
    expect(ids[0]?.context.consent).toMatchObject({ analytics: 'not_required' });
    expect(JSON.stringify(r.messages())).not.toContain('hunter2');
  });

  it('data-hx-trait wins over attribute heuristics', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML = `<form id="lead" data-hx-identify>
      <input type="email" name="other" value="decoy@acme.example">
      <input data-hx-trait="email" name="contact" value="real@acme.example">
      <input data-hx-trait="name" name="x" value="Real Name">
      <input data-hx-trait="company" name="y" value="Real Co">
    </form>`;
    submit('lead');
    await r.hx.flush();
    expect(r.messages().find((m) => m.type === 'identify')?.traits).toEqual({
      email: 'real@acme.example',
      name: 'Real Name',
      company: 'Real Co',
      $hx_form: 'lead',
    });
  });

  it('joins first_name and last_name, accepts organization, trims, skips empty', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML = `<form id="lead" data-hx-identify>
      <input name="first_name" value=" Jane ">
      <input name="last_name" value="Doe">
      <input name="organization" value=" Acme Inc ">
      <input type="email" name="e" value="   ">
    </form>`;
    submit('lead');
    await r.hx.flush();
    expect(r.messages().find((m) => m.type === 'identify')?.traits).toEqual({
      name: 'Jane Doe',
      company: 'Acme Inc',
      $hx_form: 'lead',
    });
  });

  it('ignores forms without data-hx-identify and forms with no usable fields', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML =
      FORM('', '') + `<form id="empty" data-hx-identify><input name="q" value="x"></form>`;
    submit('lead');
    submit('empty');
    await r.hx.flush();
    expect(r.messages().filter((m) => m.type === 'identify')).toHaveLength(0);
  });

  it('keeps the tracker userId and later events unchanged', async () => {
    const r = setup('full', { _hx_id: ID });
    r.hx.identify('user-9');
    document.body.innerHTML = FORM();
    submit('lead');
    r.hx.track('after');
    await r.hx.flush();
    const ms = r.messages();
    expect(ms.find((m) => m.event === 'after')?.userId).toBe('user-9');
    expect(ms.filter((m) => m.type === 'identify')).toHaveLength(2);
  });
});

describe('forms: the reserved $hx_form trait (D3)', () => {
  it('uses the form id, else its name, else "1"', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML = `
      <form id="lead" data-hx-identify><input type="email" value="a@acme.example"></form>
      <form id="byname" name="contact-us" data-hx-identify><input type="email" value="b@acme.example"></form>`;
    submit('lead');
    document.getElementById('byname')?.removeAttribute('id');
    document
      .querySelector('form[name="contact-us"]')
      ?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    document.body.innerHTML = `<form id="" data-hx-identify><input type="email" value="c@acme.example"></form>`;
    document
      .querySelector('form')
      ?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await r.hx.flush();
    const marks = r
      .messages()
      .filter((m) => m.type === 'identify')
      .map((m) => (m.traits as Record<string, unknown>).$hx_form);
    expect(marks).toEqual(['lead', 'contact-us', '1']);
  });

  it('is sent while signed in, next to the tracker userId', async () => {
    const r = setup('full', { _hx_id: ID });
    r.hx.identify('user-9');
    document.body.innerHTML = FORM();
    submit('lead');
    await r.hx.flush();
    const ids = r.messages().filter((m) => m.type === 'identify');
    expect(ids).toHaveLength(2);
    expect(ids[0]?.traits?.$hx_form).toBeUndefined();
    expect(ids[1]?.traits?.$hx_form).toBe('lead');
  });
});

describe('forms: no consent, no identification', () => {
  for (const mode of ['consent_required', 'exempt_measurement'] as const) {
    it(`sends nothing in ${mode} without the checkbox (or with it unticked)`, async () => {
      const r = setup(mode);
      document.body.innerHTML = FORM(CHECKBOX(false));
      submit('lead');
      await r.hx.flush();
      const ids = r.messages().filter((m) => m.type === 'identify' || m.event === '$consent');
      expect(ids).toHaveLength(0);
    });
  }

  it('sends nothing after a denial when the checkbox is missing or unticked', async () => {
    const r = setup('exempt_measurement');
    r.hx.consent({ analytics: false });
    await r.hx.flush();
    const before = r.messages().length;
    document.body.innerHTML = FORM(CHECKBOX(false));
    submit('lead');
    await r.hx.flush();
    expect(r.messages()).toHaveLength(before);
  });
});

describe('forms: checkbox-only consent (review M2, D7b)', () => {
  for (const mode of ['consent_required', 'exempt_measurement'] as const) {
    it(`${mode}: one identify with basis form, one $consent, no device use, next track still gated`, async () => {
      const r = setup(mode);
      document.body.innerHTML = FORM(CHECKBOX(true));
      const writesBefore = r.cookieWrites.length;
      submit('lead');
      await r.hx.flush();
      const all = r.messages();
      const identifies = all.filter((m) => m.type === 'identify');
      const evidence = all.filter((m) => m.event === '$consent');
      expect(identifies).toHaveLength(1);
      expect(evidence).toHaveLength(1);
      const [idm] = identifies as [Message];
      expect(idm.traits).toEqual({
        email: 'jane@acme.example',
        name: 'Jane Doe',
        company: 'Acme',
        $hx_form: 'lead',
      });
      expect(idm.context.consent).toEqual({
        analytics: 'granted',
        basis: 'form',
        ad_storage: 'denied',
        ad_user_data: 'denied',
        ad_personalization: 'denied',
      });
      expect(idm.anonymousId).toMatch(UUID_RE);
      expect(idm.anonymousId?.[14]).toBe('7');
      expect(idm.userId).toBeUndefined();
      const [ev] = evidence as [Message];
      expect(ev.context.harness).toMatchObject({ evidence: true, source: 'web' });
      expect(ev.properties).toMatchObject({
        mode,
        policy_version: 4,
        source: 'form',
        form_id: 'lead',
        current: { analytics: 'granted', basis: 'form' },
      });
      expect(ev.properties).toHaveProperty('previous');
      // no device use
      expect(r.cookieWrites.length).toBe(writesBefore);
      expect(r.cookieWrites.some((c) => c.startsWith('_hx_consent'))).toBe(false);
      expect(document.cookie).not.toContain('_hx_id');
      expect(localStorage.length).toBe(0);
      // the tracker's own choice is unchanged: an ordinary event is still gated
      r.hx.track('ordinary');
      await r.hx.flush();
      const ord = r.messages().filter((m) => m.event === 'ordinary');
      if (mode === 'consent_required') {
        expect(ord).toHaveLength(0);
      } else {
        expect(ord).toHaveLength(1);
        expect(ord[0]?.context.consent?.analytics).toBe('exempt');
        expect(ord[0]?.anonymousId).toBeUndefined();
      }
    });

    it(`${mode}: a fresh anonymousId per submission, never stored`, async () => {
      const r = setup(mode);
      document.body.innerHTML = FORM(CHECKBOX(true));
      submit('lead');
      submit('lead');
      await r.hx.flush();
      const ids = r
        .messages()
        .filter((m) => m.type === 'identify')
        .map((m) => m.anonymousId);
      expect(ids).toHaveLength(2);
      expect(ids[0]).not.toBe(ids[1]);
      expect(localStorage.length).toBe(0);
    });
  }

  it('after a denial, the ticked checkbox still identifies that submission only', async () => {
    const r = setup('consent_required');
    r.hx.consent({ analytics: false });
    document.body.innerHTML = FORM(CHECKBOX(true));
    submit('lead');
    await r.hx.flush();
    expect(r.messages().filter((m) => m.type === 'identify')).toHaveLength(1);
    r.hx.track('ordinary');
    await r.hx.flush();
    expect(r.messages().filter((m) => m.event === 'ordinary')).toHaveLength(0);
  });

  it('with device use allowed the normal path is used and the checkbox adds nothing', async () => {
    const r = setup('full', { _hx_id: ID });
    document.body.innerHTML = FORM(CHECKBOX(true));
    submit('lead');
    await r.hx.flush();
    const all = r.messages();
    expect(all.filter((m) => m.type === 'identify')).toHaveLength(1);
    expect(all.filter((m) => m.event === '$consent')).toHaveLength(0);
    expect(all.find((m) => m.type === 'identify')?.context.consent?.basis).toBeUndefined();
  });
});

describe('forms: granted consent in consent_required uses the normal path', () => {
  it('identifies with the stored ID once analytics is granted', async () => {
    const r = setup('consent_required', { _hx_id: ID });
    r.hx.consent({ analytics: true });
    document.body.innerHTML = FORM();
    submit('lead');
    await r.hx.flush();
    const m = r.messages().find((x) => x.type === 'identify');
    expect(m).toMatchObject({ anonymousId: ID, context: { consent: { analytics: 'granted' } } });
    expect(m?.context.consent?.basis).toBeUndefined();
  });
});
