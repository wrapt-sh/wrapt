import { Icon, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { signalsQuery } from '../api';
import { Dsec } from './Dsec';
import { PanelError } from './PanelError';
import { SIGNAL_SOURCE } from './signal-source';

/**
 * The drawer's "Signals from analytics" section (mockup `drawerCompany`, CC5b P-D3): the
 * company's signals, new and read, as link rows with the source icon, the tag, the text and
 * the "New" pill; or the mockup's empty text.
 */
export function CompanySignals({ company }: { company: string }) {
  const signals = useQuery(signalsQuery({ company, state: 'all' }));
  const items = signals.data?.items ?? [];
  return (
    <Dsec title="Signals from analytics">
      {signals.isError ? (
        <PanelError
          what="The signals"
          error={signals.error}
          onRetry={() => {
            void signals.refetch();
          }}
        />
      ) : null}
      {items.map((signal) => {
        const { icon, label } = SIGNAL_SOURCE[signal.source];
        return (
          <div
            key={signal.id}
            data-signal={signal.id}
            className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
          >
            <Icon
              icon={icon}
              size={14}
              className="flex-none"
              data-testid={`signal-icon-${signal.source}`}
            />
            <span className="tag inline-flex h-[19px] items-center rounded-[5px] bg-sunken px-2 text-[11px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
              {label}
            </span>
            <span className="min-w-0 flex-1">{signal.text}</span>
            {signal.acknowledged_at == null ? <Pill variant="accent">New</Pill> : null}
          </div>
        );
      })}
      {signals.isSuccess && items.length === 0 ? (
        <span className="text-fg-3">
          No signals yet. Web visits and product usage appear here once someone from this company
          shows up.
        </span>
      ) : null}
    </Dsec>
  );
}
