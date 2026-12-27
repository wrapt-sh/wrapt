import { describe, expect, it } from 'vitest';
import type { Contact, Person } from '../types';
import { companyCompose, personCompose } from './compose';

const person = (
  over: Partial<Person> = {},
): Pick<Person, 'key' | 'full_name' | 'emails' | 'pii_masked' | 'companies'> => ({
  key: 'P-12',
  full_name: 'Jonas Weber',
  emails: [
    { email: 'old@kestrel-robotics.example', primary: false },
    { email: 'jonas@kestrel-robotics.example', primary: true },
  ],
  pii_masked: false,
  companies: [
    {
      company: { key: 'C-4', name: 'Kestrel Robotics' },
      is_current: true,
      is_primary_contact: true,
    },
  ],
  ...over,
});

const contact = (name: string, key: string, emails: string[], masked = false): Contact => ({
  person: { key, name },
  person_id: key,
  emails: emails.map((email, i) => ({ email, primary: i === 0 })),
  is_current: true,
  is_primary_contact: false,
  pii_masked: masked,
});

describe('personCompose', () => {
  it('prefills the primary address, the source line and the CRM keys, with no context tag', () => {
    expect(personCompose(person())).toEqual({
      to: [{ name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' }],
      srcLabel: 'From Jonas Weber, CRM person',
      sourceRef: { kind: 'crm_person', ref: 'P-12' },
      subjectRefs: ['P-12', 'C-4'],
    });
  });

  it('keeps only the person key when there is no company', () => {
    expect(personCompose(person({ companies: [] })).subjectRefs).toEqual(['P-12']);
  });

  it('prefills no address when the emails are masked or missing', () => {
    expect(personCompose(person({ pii_masked: true })).to).toEqual([]);
    expect(personCompose(person({ emails: [] })).to).toEqual([]);
  });
});

describe('companyCompose', () => {
  it('addresses the first person with an email and names the company as context', () => {
    const result = companyCompose({
      key: 'C-4',
      name: 'Kestrel Robotics',
      contacts: [
        contact('No Mail', 'P-1', []),
        contact('Masked One', 'P-2', ['m•••@kestrel-robotics.example'], true),
        contact('Jonas Weber', 'P-12', ['jonas@kestrel-robotics.example']),
      ],
    });
    expect(result).toEqual({
      to: [{ name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' }],
      srcLabel: 'From Kestrel Robotics, CRM company',
      ctx: 'Kestrel Robotics',
      subject: 'Kestrel Robotics: ',
      sourceRef: { kind: 'crm_company', ref: 'C-4' },
      subjectRefs: ['C-4'],
    });
  });

  it('leaves To empty when nobody has a readable email', () => {
    expect(companyCompose({ key: 'C-4', name: 'Kestrel Robotics', contacts: [] }).to).toEqual([]);
  });
});
