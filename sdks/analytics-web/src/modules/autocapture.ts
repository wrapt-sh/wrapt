/** Autocapture module (WEB-FR-11, D7): `$click` and `$form_submit`, never field values. */

import type { JsonObject } from '@wrapt/analytics-core';
import type { WebModule, WebModuleHost } from '../types.ts';

const TARGETS = 'a, button, [data-track]';
const TEXT_MAX = 64;
const DOWNLOAD_EXT = /\.(pdf|zip|dmg|exe|csv|xlsx|docx|pptx|mp4|mp3)$/i;
// Elements whose text is user input or code, never captured.
const SKIP_TEXT = new Set(['INPUT', 'TEXTAREA', 'SELECT', 'OPTION', 'SCRIPT', 'STYLE', 'NOSCRIPT']);

function visibleText(el: Element): string {
  const parts: string[] = [];
  const walk = (node: Node): void => {
    if (parts.join(' ').length > TEXT_MAX * 4) return;
    if (node.nodeType === 3) {
      parts.push(node.nodeValue ?? '');
    } else if (node.nodeType === 1 && !SKIP_TEXT.has((node as Element).tagName)) {
      for (const c of Array.from(node.childNodes)) walk(c);
    }
  };
  if (!SKIP_TEXT.has(el.tagName)) walk(el);
  return parts.join(' ').replace(/\s+/g, ' ').trim().slice(0, TEXT_MAX);
}

function formIdOf(form: Element | null): string | undefined {
  if (!form) return undefined;
  return form.id || form.getAttribute('name') || undefined;
}

function clickProperties(el: Element, doc: Document): JsonObject {
  const p: JsonObject = { tag: el.tagName.toLowerCase() };
  if (el.id) p.el_id = el.id;
  const dt = el.getAttribute('data-track');
  if (dt) p.data_track = dt;
  const text = visibleText(el);
  if (text) p.text = text;
  const formId = formIdOf(el.closest('form'));
  if (formId) p.form_id = formId;
  if (el.tagName === 'A' && el.hasAttribute('href')) {
    try {
      const u = new URL((el as HTMLAnchorElement).href, doc.location.href);
      if (u.protocol === 'http:' || u.protocol === 'https:') {
        p.link_host = u.hostname;
        p.link_path = u.pathname;
        p.outbound = u.hostname !== doc.location.hostname;
        p.download = el.hasAttribute('download') || DOWNLOAD_EXT.test(u.pathname);
      }
    } catch {
      /* unparsable href: tag and text only */
    }
  }
  return p;
}

export interface AutocaptureModule extends WebModule {
  /** Removes the listeners (tests, SPA teardown). */
  dispose(): void;
}

export function createAutocapture(doc?: Document): AutocaptureModule {
  const cleanups: (() => void)[] = [];
  return {
    name: 'autocapture',
    setup(host: WebModuleHost) {
      const d = doc ?? (typeof document === 'undefined' ? undefined : document);
      if (!d) return;
      const onClick = (ev: Event): void => {
        const t = ev.target as Element | null;
        const el = t && typeof t.closest === 'function' ? t.closest(TARGETS) : null;
        if (el) host.track('$click', clickProperties(el, d));
      };
      const onSubmit = (ev: Event): void => {
        const form = ev.target as Element | null;
        if (!form || form.tagName !== 'FORM') return;
        const p: JsonObject = {};
        const id = formIdOf(form);
        if (id) p.form_id = id;
        const dt = form.getAttribute('data-track');
        if (dt) p.data_track = dt;
        host.track('$form_submit', p);
      };
      d.addEventListener('click', onClick, true);
      d.addEventListener('submit', onSubmit, true);
      cleanups.push(() => {
        d.removeEventListener('click', onClick, true);
        d.removeEventListener('submit', onSubmit, true);
      });
    },
    dispose() {
      for (const c of cleanups.splice(0)) c();
    },
  };
}

export const autocapture: WebModule = createAutocapture();
