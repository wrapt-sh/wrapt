import { useEnabledPlugins } from '@/shell/sdk';
import { PopBack, PopFoot, PopHead, PopTag, PopTags } from './popover-parts';

/** How many plugin names the panel shows before "+N more" (mockup `plusPluginsPop`). */
export const PLUGINS_SHOWN = 9;

/**
 * The *Plugins* panel of both composers' `+` menus (mockup `plusPluginsPop`): the plugins whose
 * tools every thread has, by name, the first nine and then "+N more" (its title names the rest).
 * Names come from the module manifests, else the plugin's id.
 */
export function PluginsPanel({ onBack }: { onBack: () => void }) {
  const plugins = [...useEnabledPlugins()].sort((a, b) =>
    a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }),
  );
  const shown = plugins.slice(0, PLUGINS_SHOWN);
  const rest = plugins.slice(PLUGINS_SHOWN);
  return (
    <>
      <PopBack label="Plugins" onBack={onBack} />
      <PopHead>Tools in every thread</PopHead>
      <PopTags>
        {shown.map((p) => (
          <PopTag key={p.id}>{p.name}</PopTag>
        ))}
        {rest.length > 0 ? (
          <PopTag className="text-fg-3" title={rest.map((p) => p.name).join(', ')}>
            +{rest.length} more
          </PopTag>
        ) : null}
      </PopTags>
      <PopFoot>
        The agent has the tools of every enabled plugin, within your own access. Admins manage
        plugins in Admin → Plugins.
      </PopFoot>
    </>
  );
}
