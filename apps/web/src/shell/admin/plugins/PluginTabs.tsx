import { cn, SegmentedControl } from '@wrapt/ui';
import { TAG } from './marketplace-ui';

export type PluginsTab = 'installed' | 'marketplaces';

/**
 * The mockup's tab bar of Admin > Plugins: Installed and Marketplaces. The marketplace count is
 * shown only when the Marketplaces tab has read the list, so the Installed tab asks for nothing
 * extra. Beside them: how many installed plugins have a newer version.
 */
export function PluginTabs({
  tab,
  onTab,
  installed,
  marketplaces,
  updates = 0,
}: {
  tab: PluginsTab;
  onTab: (tab: PluginsTab) => void;
  installed: number;
  marketplaces?: number;
  updates?: number;
}) {
  return (
    <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3">
      <SegmentedControl<PluginsTab>
        label="Plugins view"
        value={tab}
        onValueChange={onTab}
        options={[
          { value: 'installed', label: `Installed ${String(installed)}` },
          {
            value: 'marketplaces',
            label:
              marketplaces === undefined ? 'Marketplaces' : `Marketplaces ${String(marketplaces)}`,
          },
        ]}
      />
      {updates > 0 && (
        <span className={cn(TAG, 'bg-accent-soft text-xs font-medium text-accent-ink')}>
          {updates === 1 ? '1 update' : `${String(updates)} updates`}
        </span>
      )}
    </div>
  );
}
