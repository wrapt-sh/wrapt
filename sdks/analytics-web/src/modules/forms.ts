/** Forms module (WEB-FR-44, D7, D7b): identify from `form[data-hx-identify]` on submit. */

import { uuidv7, type JsonObject, type WireConsent } from '@wrapt/analytics-core';
import type { WebModule, WebModuleHost } from '../types.ts';

type TraitName = 'email' | 'name' | 'company';
const TRAITS: readonly string[] = ['email', 'name', 'company'];
const FIELDS = 'input, select, textarea';
// Never read as a trait, whatever the name attribute says.
const SKIP_TYPES = new Set(['password', 'checkbox', 'radio', 'file', 'hidden', 'submit', 'button']);

function valueOf(el: Element): string {
  return (el as HTMLInputElement).value.trim();
}

export function extractTraits(form: Element): Partial<Record<TraitName, string>> {
  const traits: Partial<Record<TraitName, string>> = {};
  const fields = Array.from(form.querySelectorAll(FIELDS));

  // 1. fields marked explicitly
  for (const el of fields) {
    const t = el.getAttribute('data-hx-trait');
    if (t && TRAITS.includes(t) && !(t in traits)) {
      const v = valueOf(el);
      if (v) traits[t as TraitName] = v;
    }
  }

  // 2. type and name attributes for what is still missing
  const byName = new Map<string, string>();
  let typeEmail: string | undefined;
  for (const el of fields) {
    if (el.hasAttribute('data-hx-trait')) continue;
    const type = ((el as HTMLInputElement).type || '').toLowerCase();
    if (SKIP_TYPES.has(type)) continue;
    const v = valueOf(el);
    if (!v) continue;
    if (type === 'email' && typeEmail === undefined) typeEmail = v;
    const n = (el.getAttribute('name') ?? '').toLowerCase();
    if (n && !byName.has(n)) byName.set(n, v);
  }
  const pick = (...names: string[]): string | undefined => {
    for (const n of names) {
      const v = byName.get(n);
      if (v) return v;
    }
    return undefined;
  };
  if (!traits.email) {
    const v = typeEmail ?? pick('email');
    if (v) traits.email = v;
  }
  if (!traits.name) {
    const first = pick('first_name');
    const last = pick('last_name');
    const v =
      pick('name', 'full_name') ??
      (first || last ? [first, last].filter(Boolean).join(' ') : undefined);
    if (v) traits.name = v;
  }
  if (!traits.company) {
    const v = pick('company', 'organization');
    if (v) traits.company = v;
  }
  return traits;
}

export interface FormsModule extends WebModule {
  /** Removes the listener (tests, SPA teardown). */
  dispose(): void;
}

export function createForms(doc?: Document): FormsModule {
  const cleanups: (() => void)[] = [];

  function onSubmit(host: WebModuleHost, ev: Event): void {
    const form = ev.target as Element | null;
    if (!form || form.tagName !== 'FORM' || !form.hasAttribute('data-hx-identify')) return;
    const traits = extractTraits(form);
    if (Object.keys(traits).length === 0) return;
    // Reserved trait: tells a form submit from a login identify (ADR-0062 rule 6).
    const formMark = form.id || form.getAttribute('name') || '1';
    const withMark: JsonObject = { ...traits, $hx_form: formMark };

    if (host.mayUseDevice()) {
      // The normal path: the core's gate, identity snapshot and consent.
      host.identify(withMark);
      return;
    }

    // D7b: the ticked checkbox authorises this submission's identification only.
    const box = form.querySelector<HTMLInputElement>('input[type="checkbox"][data-hx-consent]');
    if (!box?.checked) return;
    const anonymousId = uuidv7(); // per submission, never stored
    const granted: WireConsent = {
      analytics: 'granted',
      basis: 'form',
      ad_storage: 'denied',
      ad_user_data: 'denied',
      ad_personalization: 'denied',
    };
    const properties: JsonObject = {
      previous: host.consent() as unknown as JsonObject,
      current: granted as unknown as JsonObject,
      mode: host.mode(),
      policy_version: host.policyVersion(),
      source: 'form',
    };
    const formId = form.id || form.getAttribute('name');
    if (formId) properties.form_id = formId;
    host.send('track', {
      event: '$consent',
      anonymousId,
      properties,
      consent: granted,
      evidence: true,
    });
    host.send('identify', { anonymousId, traits: withMark, consent: granted });
  }

  return {
    name: 'forms',
    setup(host: WebModuleHost) {
      const d = doc ?? (typeof document === 'undefined' ? undefined : document);
      if (!d) return;
      const handler = (ev: Event): void => {
        onSubmit(host, ev);
      };
      d.addEventListener('submit', handler, true);
      cleanups.push(() => {
        d.removeEventListener('submit', handler, true);
      });
    },
    dispose() {
      for (const c of cleanups.splice(0)) c();
    },
  };
}

export const forms: WebModule = createForms();
