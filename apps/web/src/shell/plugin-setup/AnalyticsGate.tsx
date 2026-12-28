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
export type AnalyticsPart = keyof AnalyticsParts;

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

  const missing = states.includes('missing');
  return (
    <section aria-label={`Set up ${title}`} className="ob3 ob3-root ob3-ps" data-step="parts">
      <div className="ob3-page">
        {missing ? (
          <SetupHead title={`${title} needs one more part`}>
            Analytics is off on this server. Run this where Wrapt is installed.
          </SetupHead>
        ) : (
          <SetupHead title={`${title} cannot reach its analytics`}>
            The parts are installed but do not answer. They may still be starting. This shows how
            they are, where Wrapt is installed.
          </SetupHead>
        )}
        <SetupPanel>
          <SetupCode
            label="Command"
            text={missing ? 'wrapt server up --with-analytics' : 'wrapt server status'}
          />
          {missing ? (
            <p className="ps-hint">
              It starts the parts that store and calculate the numbers. Your data stays as it is.
            </p>
          ) : null}
        </SetupPanel>
        {checked && !parts.isFetching ? (
          <Line tone="faint">
            <span role="status">
              {missing ? 'Not there yet.' : 'Still no answer.'} It can take a minute.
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
