import {
  Activity,
  CircleDollarSign,
  FileText,
  FlaskConical,
  Globe,
  ListChecks,
  Mail,
  Megaphone,
  PanelsTopLeft,
  Puzzle,
  Users,
  Video,
  type LucideIcon,
} from 'lucide-react';
import { Options } from '../../look/choices';
import { Head, IconBox, Label, Line } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { PLUGIN_GROUPS, PRESETS, pluginCountText, presetOf, type PresetId } from '../catalog';
import type { ScreenNav } from './types';

const ICON: Record<string, LucideIcon> = {
  tasks: ListChecks,
  notes: FileText,
  boards: PanelsTopLeft,
  meetings: Video,
  crm: Users,
  campaigns: Megaphone,
  mail: Mail,
  revenue: CircleDollarSign,
  'web-analytics': Globe,
  'product-analytics': Activity,
  'ab-tests': FlaskConical,
};

/** What a plugin that receives events from outside needs. Wrapt Relay joins the sentence with OV5a. */
const NEEDS_ADDRESS = 'Needs a public address';

export interface PluginsScreenProps extends ScreenNav {
  chosen: readonly string[];
  onChange: (plugins: string[]) => void;
  /** This Wrapt has an address the internet can reach. */
  publicAddress: boolean;
}

/** "What should Wrapt include?": three presets, then every plugin as a switch. */
export function PluginsScreen({
  chosen,
  onChange,
  publicAddress,
  onBack,
  onNext,
  dots,
}: PluginsScreenProps) {
  const count = pluginCountText(chosen);
  const toggle = (id: string) => {
    onChange(chosen.includes(id) ? chosen.filter((other) => other !== id) : [...chosen, id]);
  };
  return (
    <>
      <Head dense title="What should Wrapt include?">
        Threads and Loops are always there. Change the rest any time in Admin.
      </Head>
      <div className="ob3-presets">
        <Options<PresetId>
          label="Presets"
          value={presetOf(chosen)}
          onChange={(id) => {
            onChange([...(PRESETS.find((p) => p.id === id)?.plugins ?? [])]);
          }}
          options={PRESETS.map(({ id, title, line }) => ({
            value: id,
            title,
            line,
            icon: <IconBox name={id} />,
          }))}
        />
      </div>
      <div className="ob3-panel">
        {PLUGIN_GROUPS.map((group) => (
          <div key={group.title} className="ob3-pg" role="group" aria-label={group.title}>
            <Label>{group.title}</Label>
            <div className="ob3-chips">
              {group.plugins.map((plugin) => {
                const Icon = ICON[plugin.id] ?? Puzzle;
                const warns = plugin.public === true && !publicAddress;
                return (
                  <button
                    key={plugin.id}
                    type="button"
                    className="ob3-chip"
                    aria-pressed={chosen.includes(plugin.id)}
                    title={warns ? `${plugin.description}. ${NEEDS_ADDRESS}` : plugin.description}
                    onClick={() => {
                      toggle(plugin.id);
                    }}
                  >
                    <span className="ob3-ci">
                      <Icon size={17} strokeWidth={1.7} aria-hidden="true" />
                    </span>
                    <span className="ob3-cl">{plugin.name}</span>
                    {warns ? (
                      <span className="ob3-wdot" role="img" aria-label={NEEDS_ADDRESS}>
                        !
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </div>
      {publicAddress ? null : (
        <Line
          tone="faint"
          info="Web Analytics, Product Analytics, A/B Tests and Revenue receive events or webhooks from the internet. On an address reachable only at home or on this computer they stay idle until Wrapt has a public address."
        >
          <span className="ob3-wdot" aria-hidden="true">
            !
          </span>{' '}
          needs a public address to work.
        </Line>
      )}
      <Nav
        onBack={onBack}
        onNext={onNext}
        next={count === '' ? 'Continue' : `Continue with ${count}`}
        dots={dots}
      />
    </>
  );
}
