import { afterEach, describe, expect, it } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import { makeRig, type Rig } from '../testing.ts';
import { createAutocapture } from './autocapture.ts';

const full = { mode: 'full', version: 1 } as const;
const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';

let rig: Rig | undefined;
let stop: (() => void) | undefined;
afterEach(() => {
  stop?.();
  stop = undefined;
  rig?.dispose();
  rig = undefined;
  document.body.innerHTML = '';
});

// jsdom cannot navigate; swallow the default action of clicks and submits.
document.addEventListener('click', (e) => {
  e.preventDefault();
});
document.addEventListener('submit', (e) => {
  e.preventDefault();
});

function setup(
  o: {
    policy?: { mode: 'consent_required' | 'exempt_measurement' | 'full'; version: number };
  } = {},
  init: Record<string, unknown> = {},
): Rig {
  rig = makeRig({ policy: o.policy ?? full, cookies: { _hx_id: ID }, url: '/home', init });
  const mod = createAutocapture();
  stop = () => {
    mod.dispose();
  };
  rig.hx.use(mod);
  return rig;
}

async function events(r: Rig, name: string): Promise<Message[]> {
  await r.hx.flush();
  return r.messages().filter((m) => m.event === name);
}

describe('autocapture $click', () => {
  it('captures a button with id, data-track and trimmed text; no link properties', async () => {
    const r = setup();
    document.body.innerHTML = `<button id="buy" data-track="buy_cta">  Buy   now
      please </button>`;
    document.getElementById('buy')?.click();
    const [m] = await events(r, '$click');
    expect(m?.properties).toEqual({
      tag: 'button',
      el_id: 'buy',
      data_track: 'buy_cta',
      text: 'Buy now please',
    });
    expect(m?.anonymousId).toBe(ID);
  });

  it('uses the closest a/button/[data-track] from the event target', async () => {
    const r = setup();
    document.body.innerHTML = `<a id="l" href="/pricing"><span><b id="inner">Pricing</b></span></a>`;
    document.getElementById('inner')?.click();
    const [m] = await events(r, '$click');
    expect(m?.properties).toMatchObject({
      tag: 'a',
      el_id: 'l',
      text: 'Pricing',
      link_host: 'localhost',
      link_path: '/pricing',
      outbound: false,
      download: false,
    });
  });

  it('captures any element carrying data-track', async () => {
    const r = setup();
    document.body.innerHTML = `<div data-track="hero"><p id="p">Hello</p></div>`;
    document.getElementById('p')?.click();
    const [m] = await events(r, '$click');
    expect(m?.properties).toEqual({ tag: 'div', data_track: 'hero', text: 'Hello' });
  });

  it('ignores clicks on elements that are neither links, buttons nor data-track', async () => {
    const r = setup();
    document.body.innerHTML = `<div id="d"><span id="s">x</span></div>`;
    document.getElementById('s')?.click();
    expect(await events(r, '$click')).toHaveLength(0);
  });

  it('flags outbound links by host and keeps the link host and path', async () => {
    const r = setup();
    document.body.innerHTML = `<a id="o" href="https://partner.example/docs/start?x=1#top">Partner</a>
      <a id="i" href="http://localhost/about">Home</a>`;
    document.getElementById('o')?.click();
    document.getElementById('i')?.click();
    const [o, i] = await events(r, '$click');
    expect(o?.properties).toMatchObject({
      link_host: 'partner.example',
      link_path: '/docs/start',
      outbound: true,
      download: false,
    });
    expect(i?.properties).toMatchObject({ link_host: 'localhost', outbound: false });
  });

  it('flags downloads by attribute and by file extension', async () => {
    const r = setup();
    document.body.innerHTML = `
      <a id="a" href="/files/report.PDF">pdf</a>
      <a id="b" href="/files/data.csv?v=2">csv</a>
      <a id="c" href="/export" download>export</a>
      <a id="d" href="/files/page.html">html</a>`;
    for (const id of ['a', 'b', 'c', 'd']) document.getElementById(id)?.click();
    const ms = await events(r, '$click');
    expect(ms.map((m) => (m.properties as { download: boolean }).download)).toEqual([
      true,
      true,
      true,
      false,
    ]);
  });

  it('recognises every listed download extension', async () => {
    const r = setup();
    const exts = ['pdf', 'zip', 'dmg', 'exe', 'csv', 'xlsx', 'docx', 'pptx', 'mp4', 'mp3'];
    document.body.innerHTML = exts.map((e) => `<a id="x-${e}" href="/f/a.${e}">${e}</a>`).join('');
    for (const e of exts) document.getElementById(`x-${e}`)?.click();
    const ms = await events(r, '$click');
    expect(ms).toHaveLength(exts.length);
    expect(ms.every((m) => (m.properties as { download: boolean }).download)).toBe(true);
  });

  it('truncates text to 64 characters', async () => {
    const r = setup();
    document.body.innerHTML = `<button id="b">${'x'.repeat(200)}</button>`;
    document.getElementById('b')?.click();
    const [m] = await events(r, '$click');
    expect((m?.properties as { text: string }).text).toBe('x'.repeat(64));
  });

  it('records the closest form id', async () => {
    const r = setup();
    document.body.innerHTML = `<form id="signup"><button id="go" type="button">Go</button></form>`;
    document.getElementById('go')?.click();
    const [m] = await events(r, '$click');
    expect(m?.properties).toMatchObject({ form_id: 'signup' });
  });

  it('never sends input values, value attributes or textarea content', async () => {
    const r = setup();
    document.body.innerHTML = `<div id="w" data-track="panel">
        Panel
        <input type="text" value="secret-typed-value">
        <textarea>secret textarea body</textarea>
        <select><option selected>secret option</option></select>
      </div>
      <input id="i" data-track="field" value="my-password-123">
      <button id="v" value="secret-button-value">Send</button>`;
    for (const id of ['w', 'i', 'v']) document.getElementById(id)?.click();
    await r.hx.flush();
    const wire = JSON.stringify(r.messages().filter((m) => m.event === '$click'));
    expect(wire).not.toContain('secret');
    expect(wire).not.toContain('my-password');
    expect(wire).not.toContain('"value"');
    const ms = r.messages().filter((m) => m.event === '$click');
    expect(ms).toHaveLength(3);
    expect((ms[0]?.properties as { text: string }).text).toBe('Panel');
  });

  it('goes through the normal gate: nothing is sent in consent_required without consent', async () => {
    const r = setup({ policy: { mode: 'consent_required', version: 1 } });
    document.body.innerHTML = `<button id="b">Go</button>`;
    document.getElementById('b')?.click();
    await r.hx.flush();
    expect(r.sent).toHaveLength(0);
    r.hx.consent({ analytics: true });
    await r.hx.flush();
    expect(r.messages().filter((m) => m.event === '$click')).toHaveLength(1);
  });

  it('captures when set up in app mode (the core decides whether to load the module)', async () => {
    const r = setup({}, { mode: 'app' });
    document.body.innerHTML = `<button id="b">Go</button>`;
    document.getElementById('b')?.click();
    expect(await events(r, '$click')).toHaveLength(1);
  });

  it('stops capturing after dispose', async () => {
    const r = setup();
    stop?.();
    document.body.innerHTML = `<button id="b">Go</button>`;
    document.getElementById('b')?.click();
    expect(await events(r, '$click')).toHaveLength(0);
  });
});

describe('autocapture $form_submit', () => {
  it('sends form_id and data_track and never the field values', async () => {
    const r = setup();
    document.body.innerHTML = `<form id="contact" data-track="contact_form">
        <input name="email" value="jane@acme.example"><textarea name="m">hello secret</textarea>
      </form>`;
    document
      .getElementById('contact')
      ?.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    const [m] = await events(r, '$form_submit');
    expect(m?.properties).toEqual({ form_id: 'contact', data_track: 'contact_form' });
    const wire = JSON.stringify(r.messages());
    expect(wire).not.toContain('jane@acme.example');
    expect(wire).not.toContain('hello secret');
  });

  it('omits absent ids', async () => {
    const r = setup();
    document.body.innerHTML = `<form id="f"></form>`;
    document.getElementById('f')?.dispatchEvent(new Event('submit', { bubbles: true }));
    const [m] = await events(r, '$form_submit');
    expect(m?.properties).toEqual({ form_id: 'f' });
  });
});
