import { Menu, MenuContent, MenuRadioGroup, MenuRadioItem, MenuTrigger } from '@wrapt/ui';
import { ALL_SOURCES, type RevenueSourceSummary } from '../types';

/** The source switcher: every source or one account. `s` cycles it (RevenueScreen). */
export function SourceSwitcher({
  sources,
  current,
  allowAll = true,
  onChange,
}: {
  sources: readonly RevenueSourceSummary[];
  current: string;
  /** False when the sources' currencies differ: "All sources" would add unlike money. */
  allowAll?: boolean;
  onChange: (source: string) => void;
}) {
  const label = sources.find((s) => s.key === current)?.label ?? 'All sources';
  return (
    <Menu>
      <MenuTrigger
        aria-label={`Source: ${label}`}
        className="inline-flex h-control cursor-pointer items-center gap-1 rounded-sm border border-line-2 bg-surface px-2 text-md text-fg-2 hover:text-fg"
      >
        {label}
      </MenuTrigger>
      <MenuContent align="end">
        <MenuRadioGroup value={current} onValueChange={onChange}>
          {allowAll ? (
            <MenuRadioItem closeOnClick value={ALL_SOURCES}>
              All sources
            </MenuRadioItem>
          ) : null}
          {sources.map((source) => (
            <MenuRadioItem key={source.key} closeOnClick value={source.key}>
              {source.label}
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuContent>
    </Menu>
  );
}
