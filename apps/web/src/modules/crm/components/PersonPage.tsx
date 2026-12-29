import { Avatar, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouter } from '@tanstack/react-router';
import { useEffect } from 'react';
import { Users } from 'lucide-react';
import { DirectoryMerges, EntityChip, SentPanel, usePluginEnabled } from '@/shell/sdk';
import { invalidateCrm, personQuery } from '../api';
import { fmtDate } from '../format';
import { personCompose } from '../model/compose';
import { Dsec } from './Dsec';
import { PersonActions } from './MergeActions';
import { RedirectNotice, useMergedFrom } from './RedirectNotice';
import { SendEmailButton } from './SendEmailButton';

/** The mockup's `h2` of the drawer: 19 px, -0.015em, 1.3. */
const TITLE = 'text-[19px] leading-[1.3] font-semibold tracking-[-0.015em]';
const ROW =
  'flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]';

/**
 * The person page (S4, `/crm/people/P-n`): the name, the addresses as the API returns them (the
 * server masks them without `dc:crm.pii`, so the page shows what it is given), the companies as
 * chips with the title the person holds there, and the last meeting.
 */
export function PersonPage({ refId }: { refId: string }) {
  const router = useRouter();
  const person = useQuery(personQuery(refId));
  const meetings = usePluginEnabled('meetings');
  const redirected = person.data?.redirected_from ?? undefined;
  const survivor = person.data?.key;
  // A merged key opens its survivor: replace the route, keep the old key for the notice.
  useEffect(() => {
    if (redirected === undefined || survivor === undefined) return;
    void router.navigate({
      to: '/crm/people/$key',
      params: { key: survivor },
      state: { mergedFrom: redirected },
      replace: true,
    } as never);
  }, [router, redirected, survivor]);
  const mergedFrom = useMergedFrom(redirected);
  if (person.isError)
    return (
      <p role="alert" className="px-6 py-5 text-md text-bad-ink">
        This person could not be loaded.
      </p>
    );
  if (person.data === undefined)
    return (
      <p role="status" className="px-6 py-5 text-md text-fg-3">
        Loading…
      </p>
    );
  const p = person.data;
  const name = p.full_name ?? 'Unnamed contact';
  const companyKey = p.companies[0]?.company.key;
  const emails = [...p.emails].sort((a, b) => Number(b.primary) - Number(a.primary));
  return (
    <div className="mx-auto flex w-full max-w-[720px] flex-col gap-5 px-6 pt-5 pb-8">
      <nav aria-label="Breadcrumb" className="flex items-center gap-1.5 text-sm text-fg-3">
        <Link to="/crm/people" className="hover:text-fg hover:underline">
          Contacts
        </Link>
        <span aria-hidden>/</span>
        <span className="text-fg-2">{name}</span>
      </nav>
      <div className="flex items-center gap-3">
        <Avatar name={name} />
        <h2 className={TITLE}>{name}</h2>
        <div className="ml-auto flex items-center gap-2">
          <SendEmailButton
            prefill={personCompose(p)}
            {...(companyKey === undefined
              ? {}
              : {
                  onViewTimeline: () => {
                    void router.navigate({
                      to: '/crm/companies/$key',
                      params: { key: companyKey },
                      hash: 'company-timeline',
                    } as never);
                  },
                })}
          />
          <PersonActions person={{ key: p.key, name }} />
        </div>
      </div>
      <RedirectNotice from={mergedFrom} what="person" />
      <Dsec title="Emails">
        {emails.length === 0 ? (
          <span className="text-md text-fg-3">No email on file</span>
        ) : (
          emails.map((e) => (
            <div key={e.email} className={ROW}>
              <span className="font-mono text-[11.5px] select-all">{e.email}</span>
              {e.primary && emails.length > 1 ? <span className="text-fg-3">primary</span> : null}
            </div>
          ))
        )}
        {p.pii_masked ? (
          <span className="text-sm text-fg-3">Contact details are masked for your role.</span>
        ) : null}
      </Dsec>
      <Dsec title="Companies">
        {p.companies.length === 0 ? (
          <span className="text-md text-fg-3">Not linked to a company</span>
        ) : (
          p.companies.map((a) => (
            <div key={a.company.key} className={ROW}>
              <EntityChip
                refId={a.company.key}
                title={a.company.name}
                icon={<Icon icon={Users} size={12} />}
              />
              {a.title ? <span className="text-fg-3">{a.title}</span> : null}
              {a.is_current ? null : <span className="text-fg-3">(former)</span>}
              {a.is_primary_contact ? <span className="text-fg-3">primary contact</span> : null}
            </div>
          ))
        )}
      </Dsec>
      <SentPanel sourceKind="crm_person" sourceRef={p.key} />
      {meetings ? (
        <Dsec title="Last meeting">
          <span className="text-md">
            {p.last_meeting_at ? (
              fmtDate(p.last_meeting_at)
            ) : (
              <span className="text-fg-3">None yet</span>
            )}
          </span>
        </Dsec>
      ) : null}
      <DirectoryMerges refId={p.key} kind="person" onChanged={invalidateCrm} />
    </div>
  );
}
