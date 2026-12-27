import { TAB_LABEL, type Tab } from '../types';
import { Panel } from './Panel';

/**
 * A tab body that a later group of DT7c-b replaces (S2: Overview, MRR movements, Cohorts, Cash
 * flow; S3: Customers, Churn, Metered, Segments). It shows which tab and source it stands for.
 */
export function TabStub({ tab, source }: { tab: Tab; source: string }) {
  return (
    <div data-revenue-tab={tab} data-revenue-source={source}>
      <Panel title={TAB_LABEL[tab]}>
        <p className="text-fg-2">This view is not available yet.</p>
      </Panel>
    </div>
  );
}
