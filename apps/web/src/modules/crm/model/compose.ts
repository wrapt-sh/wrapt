import type { Contact, Person } from '../types';

/** What the compose dialog opens with (a subset of `ComposeEmailDialogProps`). */
export interface ComposePrefill {
  to: { name: string; email: string }[];
  srcLabel: string;
  ctx?: string;
  subject?: string;
  /** `source_ref` of the send: the person or the company it starts from. */
  sourceRef: { kind: 'crm_person' | 'crm_company'; ref: string };
  subjectRefs: string[];
}

/**
 * The prefill of Send email on a person (mockup `mlComposePerson`): To is the person's primary
 * address (the first one when none is primary), the source line names the person, no context tag,
 * and the send is recorded against the person and their company. A masked address is never put in
 * To: the server shows `j•••@domain` without the PII class, and the sender types the address.
 */
export function personCompose(
  person: Pick<Person, 'key' | 'full_name' | 'emails' | 'pii_masked' | 'companies'>,
): ComposePrefill {
  const name = person.full_name ?? 'Unnamed contact';
  const first = [...person.emails].sort((a, b) => Number(b.primary) - Number(a.primary))[0];
  const company = person.companies[0]?.company.key;
  return {
    to: first && !person.pii_masked ? [{ name, email: first.email }] : [],
    srcLabel: `From ${name}, CRM person`,
    sourceRef: { kind: 'crm_person', ref: person.key },
    subjectRefs: company === undefined ? [person.key] : [person.key, company],
  };
}

/**
 * The prefill of Send email on a company (mockup `mlComposeCompany`): To is the first contact with
 * a readable email, the context tag and the subject prefix are the company's name.
 */
export function companyCompose(company: {
  key: string;
  name: string;
  contacts: readonly Contact[];
}): ComposePrefill {
  const contact = company.contacts.find((c) => !c.pii_masked && c.emails.length > 0);
  const email = contact?.emails.find((e) => e.primary) ?? contact?.emails[0];
  return {
    to: contact && email ? [{ name: contact.person.name, email: email.email }] : [],
    srcLabel: `From ${company.name}, CRM company`,
    ctx: company.name,
    subject: `${company.name}: `,
    sourceRef: { kind: 'crm_company', ref: company.key },
    subjectRefs: [company.key],
  };
}
