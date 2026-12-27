import { useQuery } from '@tanstack/react-query';
import { useSearch } from '@tanstack/react-router';
import { companyListQuery, personListQuery, signalCountQuery } from '../api';

/** The Companies tab count of the view bar (mockup `vCrm`): the relevant companies. */
export function CompaniesCount() {
  const { data } = useQuery(companyListQuery({ limit: 1, include_total: true, view: 'relevant' }));
  return data?.total === undefined ? null : <>{data.total}</>;
}

/** The Contacts tab count of the view bar. */
export function ContactsCount() {
  const { data } = useQuery(personListQuery({ limit: 1, include_total: true }));
  return data?.total === undefined ? null : <>{data.total}</>;
}

/** The Signals tab count of the view bar (mockup `vCrm`): "N new", nothing when none are new. */
export function SignalsCount() {
  // The Owner select narrows the count as it narrows the list (the mockup counts the filtered list).
  const owner = useSearch({ strict: false, select: (s: { owner?: unknown }) => s.owner });
  const { data } = useQuery(signalCountQuery('new', typeof owner === 'string' ? owner : undefined));
  return data === undefined || data.count === 0 ? null : <>{data.count} new</>;
}

export default CompaniesCount;
