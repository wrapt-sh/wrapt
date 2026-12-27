import { Link } from '@tanstack/react-router';
import { SETTINGS, SETTINGS_LABEL, type SettingsSection } from '../types';
import { MappingSettings } from './settings/MappingSettings';
import { MethodologySettings } from './settings/MethodologySettings';
import { OverridesSettings } from './settings/OverridesSettings';
import { SourcesSettings } from './settings/SourcesSettings';

const BODY: Record<SettingsSection, () => React.JSX.Element> = {
  sources: SourcesSettings,
  methodology: MethodologySettings,
  overrides: OverridesSettings,
  mapping: MappingSettings,
};

const TAB_CLASS =
  'inline-flex h-6.5 items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg data-[status=active]:border-line-2 data-[status=active]:bg-surface data-[status=active]:text-fg data-[status=active]:shadow-sm';

/**
 * The Revenue settings (Sources, Methodology, Overrides, Mapping), reached from the overflow menu.
 * S1 owns the frame and its navigation; S4 fills each page's body (`./settings/`).
 */
export function SettingsPage({ section }: { section: SettingsSection }) {
  const Body = BODY[section];
  return (
    <div className="px-6 pt-5 pb-8">
      <nav aria-label="Revenue settings" className="mb-4 flex items-center gap-1">
        <Link to="/revenue" className={TAB_CLASS}>
          Revenue
        </Link>
        {SETTINGS.map((id) => (
          <Link
            key={id}
            to="/revenue/settings/$section"
            params={{ section: id }}
            className={TAB_CLASS}
            aria-current={id === section ? 'page' : undefined}
            data-status={id === section ? 'active' : undefined}
          >
            {SETTINGS_LABEL[id]}
          </Link>
        ))}
      </nav>
      <Body />
    </div>
  );
}
