import { describe, expect, it } from 'vitest';
import { contactHome, isContactRef } from './contact-home';

describe('isContactRef', () => {
  it.each(['P-214', 'c-12', 'P-214#emails'])('%s is a person or an organization', (ref) => {
    expect(isContactRef(ref)).toBe(true);
  });

  it.each(['D-9', 'T-205', 'PC-88', 'stripe:acme:cus_123', 'nope', ''])('%s is not', (ref) => {
    expect(isContactRef(ref)).toBe(false);
  });
});

describe('contactHome: who draws a contact', () => {
  // The server answers a page of the CRM only where the CRM opens the contact for this reader.
  const crmPage = { url: '/crm/people/P-214' };
  const noCrmPage = { url: '/?peek=P-214' };

  it('is the CRM while the CRM is on and knows the contact', () => {
    expect(contactHome(crmPage, true)).toBe('crm');
    expect(contactHome({ url: '/crm/companies/C-12' }, true)).toBe('crm');
  });

  it('is the panel while the CRM is switched off in the project', () => {
    expect(contactHome(noCrmPage, true)).toBe('panel');
  });

  it('is the panel while the CRM plugin is off', () => {
    expect(contactHome(noCrmPage, true)).toBe('panel');
  });

  it('is the panel while a setting hides the CRM, which only the web app knows', () => {
    expect(contactHome(crmPage, false)).toBe('panel');
  });

  it('is the panel for a contact another plugin made and the CRM does not have yet', () => {
    expect(contactHome(noCrmPage, true)).toBe('panel');
  });

  it('is the panel when the answer has no page', () => {
    expect(contactHome({ url: null }, true)).toBe('panel');
  });
});
