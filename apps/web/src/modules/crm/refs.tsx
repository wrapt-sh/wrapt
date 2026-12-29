import { buttonVariants, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { User } from 'lucide-react';
import type { ReactNode } from 'react';
import {
  DirectoryMerges,
  PersonName,
  useEntity,
  type PeekComponentProps,
  type RefComponentProps,
} from '@/shell/sdk';
import { invalidateCrm } from './api';
import { StageGlyph } from './components/StageGlyph';
import { fmtDay, money } from './format';
import type { Company, Deal, Person, StageKind } from './types';

// P5: the shell slots of the three CRM refs: hover cards (company, person, deal) and the person
// peek. `?peek=C-n` and `?peek=D-n` render the company drawer; the manifest points both at
// `CompanyDrawer` directly, because it renders its own title.

export function PersonChipIcon() {
  return <Icon icon={User} size={12} aria-hidden />;
}

function StageGlyphName({ stage, kind, name }: { stage: string; kind: StageKind; name: string }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <StageGlyph stage={stage} kind={kind} name={name} />
      {name}
    </span>
  );
}

function Card({ label, children }: { label: string; children: ReactNode }) {
  return (
    <article aria-label={label} className="max-w-80 space-y-3 text-fg">
      {children}
    </article>
  );
}

function Rows({ children }: { children: ReactNode }) {
  return (
    <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-2 text-sm">{children}</dl>
  );
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-fg-2">{label}</dt>
      <dd className="min-w-0">{children}</dd>
    </>
  );
}

const Loading = ({ what }: { what: string }) => (
  <p role="status" className="text-sm text-fg-2">
    Loading {what}…
  </p>
);
const Unavailable = () => <p className="text-sm text-fg-2">Unavailable</p>;

/** The full entity: a row borrowed from a cached list (the shell's placeholder) lacks the details. */
function useFullEntity(refId: string) {
  const query = useEntity(refId);
  return {
    isError: query.isError,
    entity: query.isPlaceholderData ? undefined : (query.data as unknown),
  };
}

const seatsOf = (company: Company): number | null => {
  const seats = company.custom['seats'];
  return typeof seats === 'number' && seats > 0 ? seats : null;
};

/** Seats and what the company is worth a month: the deal's value from the API. */
function sizeText(seats: number | null, deal: Deal | null | undefined): string {
  const cents = deal?.value_cents ?? null;
  const size = seats === null ? null : `${String(seats)} ${seats === 1 ? 'seat' : 'seats'}`;
  const value = cents === null ? null : `${money(cents / 100)}/mo`;
  return [size, value].filter(Boolean).join(' · ') || 'Size unknown';
}

const nextActionText = (deal: Deal | null | undefined): string => {
  const next = deal?.next_action;
  if (!next) return 'None';
  const kind = next.kind === 'meeting' ? 'Meeting' : 'Follow-up';
  return next.due ? `${kind} · ${fmtDay(next.due)}` : kind;
};

/** The company's hover card: stage, owner, seats and value, next action. */
export function CompanyHoverCard({ refId }: RefComponentProps) {
  const { entity, isError } = useFullEntity(refId);
  const company = entity as Company | undefined;
  if (isError) return <Unavailable />;
  if (!company) return <Loading what="company" />;
  const deal = company.deal ?? null;
  return (
    <Card label={`Company ${company.name}`}>
      <p className="text-md font-medium">{company.name}</p>
      <Rows>
        <Row label="Stage">
          {deal ? (
            <StageGlyphName stage={deal.stage} kind={deal.stage_kind} name={deal.stage_name} />
          ) : (
            'No deal'
          )}
        </Row>
        <Row label="Owner">
          {company.owner_id ? <PersonName userId={company.owner_id} /> : 'Unassigned'}
        </Row>
        <Row label="Seats">{sizeText(seatsOf(company), deal)}</Row>
        <Row label="Next action">{nextActionText(deal)}</Row>
      </Rows>
    </Card>
  );
}

/** The deal's hover card: its company, stage and value. */
export function DealHoverCard({ refId }: RefComponentProps) {
  const { entity, isError } = useFullEntity(refId);
  const deal = entity as Deal | undefined;
  if (isError) return <Unavailable />;
  if (!deal) return <Loading what="deal" />;
  return (
    <Card label={`Deal ${deal.company.name}`}>
      <p className="text-md font-medium">{deal.company.name}</p>
      <Rows>
        <Row label="Stage">
          <StageGlyphName stage={deal.stage} kind={deal.stage_kind} name={deal.stage_name} />
        </Row>
        <Row label="Value">
          {deal.value_cents == null ? 'Size unknown' : `${money(deal.value_cents / 100)}/mo`}
        </Row>
      </Rows>
    </Card>
  );
}

const primaryAffiliation = (person: Person) =>
  person.companies.find((a) => a.is_primary_contact && a.is_current) ??
  person.companies.find((a) => a.is_current) ??
  person.companies[0];
const primaryEmail = (person: Person): string | undefined =>
  (person.emails.find((e) => e.primary) ?? person.emails[0])?.email;

/** The person's hover card: title, company and the email as the API returns it (masked without the class). */
export function PersonHoverCard({ refId }: RefComponentProps) {
  const { entity, isError } = useFullEntity(refId);
  const person = entity as Person | undefined;
  if (isError) return <Unavailable />;
  if (!person) return <Loading what="person" />;
  const affiliation = primaryAffiliation(person);
  return (
    <Card label={`Person ${person.full_name ?? person.key}`}>
      <p className="text-md font-medium">{person.full_name ?? 'Unnamed person'}</p>
      <Rows>
        <Row label="Title">{affiliation?.title ?? 'No title'}</Row>
        <Row label="Company">{affiliation?.company.name ?? 'No company'}</Row>
        <Row label="Email">{primaryEmail(person) ?? 'No email'}</Row>
      </Rows>
    </Card>
  );
}

/** `?peek=P-n`: a compact person card with a link to the person's page. */
export function PersonPeek({ refId }: PeekComponentProps) {
  const { entity, isError } = useFullEntity(refId);
  const person = entity as Person | undefined;
  if (isError) return <Unavailable />;
  if (!person) return <Loading what="person" />;
  return (
    <section aria-label={`Person ${person.full_name ?? person.key}`} className="space-y-4 p-4">
      <header className="space-y-1">
        <h3 className="text-lg font-semibold">{person.full_name ?? 'Unnamed person'}</h3>
        {person.companies.length > 0 && (
          <ul className="text-sm text-fg-2">
            {person.companies.map((a) => (
              <li key={a.company.key}>
                {a.title ? `${a.title}, ` : ''}
                <Link
                  to="/crm/companies/$key"
                  params={{ key: a.company.key }}
                  className="text-fg underline underline-offset-2"
                >
                  {a.company.name}
                </Link>
                {!a.is_current && ' (former)'}
              </li>
            ))}
          </ul>
        )}
      </header>
      <Rows>
        <Row label="Email">{primaryEmail(person) ?? 'No email'}</Row>
        {person.phone && <Row label="Phone">{person.phone}</Row>}
      </Rows>
      <Link
        to="/crm/people/$key"
        params={{ key: person.key }}
        className={buttonVariants({ size: 'sm' })}
      >
        Open contact page
      </Link>
      <DirectoryMerges refId={person.key} kind="person" onChanged={invalidateCrm} />
    </section>
  );
}
