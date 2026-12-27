// Source: shadcn/ui tabs (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.tabs`, `.tab`, final override).
import { Tabs as BaseTabs } from '@base-ui/react/tabs';
import { cnState } from '../lib/cn';

export function Tabs({ className, ...props }: BaseTabs.Root.Props) {
  return (
    <BaseTabs.Root data-slot="tabs" className={cnState('flex flex-col', className)} {...props} />
  );
}

/** The tab strip. Arrow keys move the selection (`activateOnFocus`), as in the mockup. */
export function TabsList({ className, activateOnFocus = true, ...props }: BaseTabs.List.Props) {
  return (
    <BaseTabs.List
      data-slot="tabs-list"
      activateOnFocus={activateOnFocus}
      className={cnState(
        '-m-1 flex items-center gap-1 overflow-x-auto p-1 max-[600px]:[scrollbar-width:none] max-[600px]:[&::-webkit-scrollbar]:hidden',
        className,
      )}
      {...props}
    />
  );
}

export interface TabsTabProps extends BaseTabs.Tab.Props {
  /** An optional count, in `--fg-2` (not `--fg-3`: that fails 4.5:1 on the hover background). */
  count?: number | undefined;
}

export function TabsTab({ className, count, children, ...props }: TabsTabProps) {
  return (
    <BaseTabs.Tab
      data-slot="tabs-tab"
      className={cnState(
        'inline-flex h-control shrink-0 items-center gap-1.5 rounded-sm px-2.25 text-md font-medium whitespace-nowrap text-fg-2 select-none hover:bg-hover hover:text-fg data-active:bg-hover data-active:text-fg data-disabled:cursor-default data-disabled:opacity-50 data-disabled:hover:bg-transparent',
        className,
      )}
      {...props}
    >
      {children}
      {count === undefined ? null : (
        <span data-slot="tabs-count" className="font-mono text-2xs text-fg-2">
          {count}
        </span>
      )}
    </BaseTabs.Tab>
  );
}

export function TabsPanel({ className, ...props }: BaseTabs.Panel.Props) {
  return <BaseTabs.Panel data-slot="tabs-panel" className={className} {...props} />;
}
