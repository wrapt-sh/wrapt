import { useQuery } from '@tanstack/react-query';
import {
  CONSENT_CALL,
  Label,
  SetupCode,
  SetupHead,
  SetupPanel,
  SetupRow,
  SetupState,
  sinceText,
  useAnalyticsAddress,
} from '@/shell/sdk/setup';
import { liveQuery } from '../api';
import { CountrySource, useDbIp } from '../components/CountrySource';
import { isCountry, visitCountry } from '../report';

/** How often the last question looks for a visit. */
const VISIT_REFRESH_MS = 5_000;

export interface FirstVisitState {
  arrived: boolean;
  /** Visits could not be read. */
  failed: boolean;
  /** More than one is there. */
  several: boolean;
  /** The newest one. */
  path: string;
  country: string;
  /** How long ago it was. */
  since: string;
}

const NOTHING = { arrived: false, several: false, path: '', country: '', since: '' };

/**
 * The visits of a new site, newest first. It goes on looking after the first one, so a person who
 * corrects the forwarding rule sees the country of the next.
 */
export function useFirstVisit(property: string | undefined): FirstVisitState {
  const live = useQuery({
    ...liveQuery(property ?? ''),
    enabled: property !== undefined,
    refetchInterval: VISIT_REFRESH_MS,
  });
  const visits = (live.data?.events ?? []).filter((e) => e.event === '$pageview');
  const newest = visits[0];
  if (newest === undefined) return { ...NOTHING, failed: live.isError };
  return {
    arrived: true,
    failed: false,
    several: visits.length > 1,
    path: newest.path,
    country: newest.country,
    since: sinceText(newest.timestamp, live.dataUpdatedAt),
  };
}

export interface FirstVisitProps {
  state: FirstVisitState;
  host: string;
  /** Somebody is asked before they are measured. */
  asks: boolean;
  again: boolean;
}

/** The cookie banner, where somebody is asked first, and the wait for the first visit. */
export function FirstVisit({ state, host, asks, again }: FirstVisitProps) {
  const { knowsCountry } = useAnalyticsAddress();
  const dbIp = useDbIp();
  const known = isCountry(state.country);
  return (
    <>
      {asks ? (
        <>
          <SetupHead title="Connect your cookie banner">
            Where visitors are asked first, Wrapt waits for their answer.
          </SetupHead>
          <SetupPanel>
            <Label>Call this when a visitor agrees</Label>
            <SetupCode label="Consent call" text={CONSENT_CALL} />
            <SetupRow>
              <span>No banner yet? Any cookie banner works.</span>
            </SetupRow>
          </SetupPanel>
        </>
      ) : (
        <SetupHead title="Open your site once">Wrapt shows the first visit here.</SetupHead>
      )}
      <SetupPanel gap={asks}>
        {state.arrived ? (
          <SetupState done title={again || state.several ? 'Latest visit' : 'First visit received'}>
            {[state.path, visitCountry(state.country), state.since].join(' · ')}
          </SetupState>
        ) : (
          <SetupState done={false} title="Waiting for the first visit">
            {state.failed
              ? 'Wrapt cannot read the visits right now.'
              : asks
                ? `Open ${host} and accept the cookie banner.`
                : `Open ${host}. It shows here within a few seconds.`}
          </SetupState>
        )}
        {state.arrived && knowsCountry ? (
          <ul className="ps-hints">
            <li>
              {known ? 'Not your country? ' : ''}Check that the forwarding rule names the visitor’s
              address.
            </li>
            {dbIp ? (
              <li>
                <CountrySource />
              </li>
            ) : null}
          </ul>
        ) : null}
      </SetupPanel>
    </>
  );
}
