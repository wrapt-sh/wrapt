import type { Paths } from '@wrapt/api-client/client';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { auxQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { useShellServices } from '../services';
import type { ModuleSetupProps } from '../sdk/manifest';
import { Line } from '../setup/look/parts';
import { Nav } from '../setup/look/Shell';
import { SetupCode, SetupHead, SetupPanel } from './parts';
import '../setup/look/setup.css';
import './plugin-setup.css';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
export type AnalyticsParts = Json<Paths['/api/v1/analytics/parts']['get']['responses'][200]>;
/** The parts a plugin can need: the store, the collector, and the service that calculates revenue. */
export type AnalyticsPart = 'store' | 'collector' | 'revenue';

/** Which server parts the analytics plugins have here (administrators only). */
export const analyticsPartsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<AnalyticsParts>({
    module: 'shell',
    name: 'analytics-parts',
    fetch: (signal) => api.request<AnalyticsParts>('GET', '/api/v1/analytics/parts', { signal }),
  }),
  retry: false,
  staleTime: 0,
});

export interface AnalyticsAddress {
  /** Where visitors' computers reach this server; the page's own address when that is unknown. */
  address: string;
  /** False when only this computer or a private network reaches it. */
  isPublic: boolean;
  /** Whether the server can tell which country a visitor is in. */
  knowsCountry: boolean;
}

/** What the questions about a site need to know of the server (ADR-0133). */
export function useAnalyticsAddress(): AnalyticsAddress {
  const { api } = useShellServices();
  const parts = useQuery(analyticsPartsQuery(api));
  return {
    address: parts.data?.public_address ?? window.location.origin,
    isPublic: parts.data?.public ?? true,
    knowsCountry: parts.data?.country === 'table',
  };
}

export interface AnalyticsGateProps extends Pick<ModuleSetupProps, 'again' | 'onEnd'> {
  /** The plugin, as people know it. */
  title: string;
  /** The parts it cannot work without. */
  needs: readonly AnalyticsPart[];
  children: ReactNode;
}

/**
 * The questions of a plugin that needs the analytics parts of the server (ADR-0133), or, while a
 * part is missing, how to add it (mockup `psOff`). The questions stay once they are shown: a part
 * that stops answering later does not take them away.
 */
export function AnalyticsGate({ title, needs, again, onEnd, children }: AnalyticsGateProps) {
  const { api } = useShellServices();
  const parts = useQuery(analyticsPartsQuery(api));
  const [passed, setPassed] = useState(false);
  const [checked, setChecked] = useState(false);
  const states = needs.map((part) => parts.data?.[part] ?? 'ready');
  // An answer that cannot be read decides nothing; the questions say themselves what fails.
  const ready = !parts.isPending && states.every((s) => s === 'ready');
  if (ready && !passed) setPassed(true);
  if (passed) return children;
  if (parts.isPending) return null;

  const missing = states.includes('missing') || states.includes('off');
  const noBuckets = !missing && states.includes('archive_missing');
  return (
    <section aria-label={`Set up ${title}`} className="ob3 ob3-root ob3-ps" data-step="parts">
      <div className="ob3-page">
        {missing ? (
          <SetupHead title={`${title} needs one more part`}>
            Analytics is off on this server. Run this where Wrapt is installed.
          </SetupHead>
        ) : noBuckets ? (
          <SetupHead title={`${title} needs two storage buckets`}>
            What arrives is kept as a file for a few days, and your file storage does not let Wrapt
            create the buckets for it. Create these two, with the prefix of the others. Then restart
            Wrapt: it looks for them only when it starts.
          </SetupHead>
        ) : (
          <SetupHead title={`${title} cannot reach its analytics`}>
            The parts are installed but do not answer. They may still be starting. This shows how
            they are, where Wrapt is installed.
          </SetupHead>
        )}
        <SetupPanel>
          {noBuckets ? (
            <>
              <SetupCode label="Buckets" text={'<prefix>-analytics-raw\n<prefix>-analytics-pii'} />
              <p className="ps-hint">When they are there, run this where Wrapt is installed.</p>
              {/* `up` alone leaves a running server as it is. */}
              <SetupCode label="Restart command" text={'wrapt server down\nwrapt server up'} />
              <p className="ps-hint">
                Nobody can use Wrapt while it restarts. Your data stays as it is.
              </p>
            </>
          ) : (
            <SetupCode
              label="Command"
              text={missing ? 'wrapt server up --with-analytics' : 'wrapt server status'}
            />
          )}
          {missing ? (
            <p className="ps-hint">
              It starts the parts that store and calculate the numbers. Your data stays as it is.
            </p>
          ) : null}
        </SetupPanel>
        {checked && !parts.isFetching ? (
          <Line tone="faint">
            <span role="status">
              {noBuckets
                ? 'Not there yet. Did the server start again after you made them?'
                : `${missing ? 'Not there yet.' : 'Still no answer.'} It can take a minute.`}
            </span>
          </Line>
        ) : null}
        <Nav
          next={parts.isFetching ? 'Checking…' : 'Check again'}
          disabled={parts.isFetching}
          onNext={() => {
            void parts.refetch().then(() => {
              setChecked(true);
            });
          }}
          skip={{
            label: again ? 'Close' : 'Skip for now',
            onSkip: () => {
              void onEnd('skipped');
            },
          }}
        />
      </div>
    </section>
  );
}
