import { useQuery } from '@tanstack/react-query';
import { propertiesQuery } from '../api';

/**
 * Whose table the countries come from, as its licence asks (ADR-0133 section 4, CC BY 4.0). It
 * stands next to countries wherever they are shown.
 */
export const CountrySource = () => (
  <a
    href="https://db-ip.com"
    target="_blank"
    rel="noreferrer"
    className="underline-offset-2 hover:underline"
  >
    IP Geolocation by DB-IP
  </a>
);

/** Whether visits get their country from that table; a server can use another one, or none. */
export const useDbIp = (): boolean => useQuery(propertiesQuery()).data?.country_source === 'db_ip';

/** The same line below a list of countries. */
export const CountryNote = () =>
  useDbIp() ? (
    <p className="mt-2.5 text-xs text-fg-3">
      <CountrySource />
    </p>
  ) : null;
