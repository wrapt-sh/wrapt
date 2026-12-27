import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { fieldsQuery } from '../api';
import { fmtDay, fmtN } from '../format';
import type { Company, CustomFieldDefinition, Deal } from '../types';
import { Dsec } from './Dsec';
import { ProvenanceMarker } from './ProvenanceMarker';

const asNumber = (value: unknown): number | null => (typeof value === 'number' ? value : null);
const asList = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : [];

/** A choice outside the list reads "Other (value)" (ADR-0080 `allow_other`). */
function stack(values: string[], definition: CustomFieldDefinition | undefined): string {
  const choices = (definition?.options as { choices?: string[] } | undefined)?.choices;
  if (values.length === 0) return '–';
  return values
    .map((v) => (choices === undefined || choices.includes(v) ? v : `Other (${v})`))
    .join(', ');
}

/** The mockup's `.kv` row: a 130 px key and a value; the value carries the field's marker. */
function Row({
  label,
  children,
  field,
}: {
  label: string;
  children: ReactNode;
  field?: Company['fields'][string] | undefined;
}) {
  return (
    <>
      <span className="text-fg-3">{label}</span>
      <span className="flex min-w-0 items-start gap-1.5">
        <span className="min-w-0 flex-1">{children}</span>
        <ProvenanceMarker field={field} label={label} />
      </span>
    </>
  );
}

/**
 * The company profile (mockup `coSections` Profile): seats, org size, the
 * profile questions, the existing-customer flag, the pilot start and the workspace. Each value carries its
 * provenance marker (CRM-FR-11). The profile questions are filled in by people, loops and imports
 * and read here; the owner and the next action live in the Properties.
 */
export function CompanyProfile({ company, deal }: { company: Company; deal?: Deal | undefined }) {
  const definitions = useQuery(fieldsQuery('company'));
  const definition = (key: string) => definitions.data?.find((d) => d.key === key);
  const custom = company.custom as Record<string, unknown>;
  const seats = asNumber(custom['seats']);
  const orgSize = asNumber(custom['org_size']);
  const useCases = asList(custom['use_cases']);
  const pilotStart = deal?.custom['pilot_start'];
  const field = (key: string) => company.fields[`custom.${key}`];
  const customerDefinition = definition('existing_customer');
  const existingCustomer =
    (company.summary?.customer_of?.length ?? 0) > 0 || custom['existing_customer'] === true;
  const accounts = (company.accounts ?? []).filter((a) => a.status === 'linked');
  const activeUsers = company.summary?.product_active_users_7d ?? null;

  return (
    <Dsec title="Profile">
      <div className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
        <Row label="Seats" field={field('seats')}>
          {seats ? fmtN(seats) : '–'}
        </Row>
        <Row label="Org size" field={field('org_size')}>
          {orgSize ? fmtN(orgSize) : '–'}
        </Row>
        <Row label="Use cases" field={field('use_cases')}>
          {useCases.length === 0 ? (
            '–'
          ) : (
            <span className="flex flex-wrap gap-[5px]">
              {useCases.map((useCase) => (
                <span
                  key={useCase}
                  className="tag inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]"
                >
                  {useCase}
                </span>
              ))}
            </span>
          )}
        </Row>
        <Row label="Industry" field={field('industry')}>
          {stack(asList(custom['industry']), definition('industry'))}
        </Row>
        <Row label="Regions" field={field('regions')}>
          {stack(asList(custom['regions']), definition('regions'))}
        </Row>
        <Row label="Languages" field={field('languages')}>
          {stack(asList(custom['languages']), definition('languages'))}
        </Row>
        <Row
          label={customerDefinition?.label ?? 'Existing customer'}
          field={field('existing_customer')}
        >
          {existingCustomer ? 'Yes' : 'No'}
        </Row>
        {typeof pilotStart === 'string' ? (
          <Row label="Pilot started" field={deal?.fields['custom.pilot_start']}>
            {fmtDay(pilotStart)}
          </Row>
        ) : null}
        {accounts.length > 0 ? (
          <Row label="Workspace">
            <span className="font-mono">
              {accounts.map((a) => a.name ?? 'Unnamed workspace').join(', ')}
            </span>
            {activeUsers === null ? null : ` · ${fmtN(activeUsers)} weekly active users`}
          </Row>
        ) : null}
      </div>
    </Dsec>
  );
}
