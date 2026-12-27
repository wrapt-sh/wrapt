import { SegmentedControl } from '@wrapt/ui';

export type PluginsTab = 'installed' | 'marketplaces';

/**
 * The mockup's tab bar of Admin > Plugins: Installed and Marketplaces. The marketplace count is
 * shown only when the Marketplaces tab has read the list, so the Installed tab asks for nothing
 * extra.
 */
export function PluginTabs({
  tab,
  onTab,
  installed,
  marketplaces,
}: {
  tab: PluginsTab;
  onTab: (tab: PluginsTab) => void;
  installed: number;
  marketplaces?: number;
}) {
  return (
    <div className="px-3.5 pt-3">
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
    </div>
  );
}
