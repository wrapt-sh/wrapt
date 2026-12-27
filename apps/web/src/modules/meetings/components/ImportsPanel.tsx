import type { RecorderStatus } from '../types';
import { Panel } from './Panel';

/** The mockup's Storage panel, in M0 the last 30 days of imports as its `.kv` block. */
export function ImportsPanel({ status }: { status: RecorderStatus }) {
  return (
    <Panel title="Imports">
      <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
        <dt className="text-fg-3">Imported (30 days)</dt>
        <dd>{status.imported_30d}</dd>
        <dt className="text-fg-3">Failed</dt>
        <dd>{status.failed_30d}</dd>
        <dt className="text-fg-3">Not imported</dt>
        <dd>{status.skipped_30d}</dd>
      </dl>
    </Panel>
  );
}
