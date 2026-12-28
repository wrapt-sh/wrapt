import { useQuery } from '@tanstack/react-query';
import { useRouterState } from '@tanstack/react-router';
import { useEffect, useMemo, useState } from 'react';
import { useShellServices } from '../services';
import type { ModuleSetupProps } from '../sdk/manifest';
import {
  changeProperty,
  createProperty,
  createServerKey,
  isOfProject,
  savePolicy,
  setupPropertiesQuery,
  type NewProperty,
  type PolicyBody,
  type SetupProperty,
} from './property';
import { noteStarted, startedSetup } from './started';

type Kind = SetupProperty['kind'];

/** What each setup creates, and what a project that uses the plugin already has. */
const MODULES = {
  web: { makes: 'web', used: ['web'] },
  // A server that sends events needs no app.
  product: { makes: 'app', used: ['app', 'server'] },
} as const satisfies Record<string, { makes: Kind; used: readonly Kind[] }>;

export interface SetupPropertyOptions extends Pick<
  ModuleSetupProps,
  'again' | 'project' | 'onNotNeeded'
> {
  module: keyof typeof MODULES;
}

export interface SetupPropertyState {
  /** The questions are shown; before that nothing is, and maybe the setup ends at once. */
  asked: boolean;
  /** The site or app this setup is about, once it exists. */
  property: SetupProperty | undefined;
  /** Every site, app and server of this project. */
  here: readonly SetupProperty[];
  /**
   * Creates it, or saves what changed. The setup goes on with the one it created, also after the
   * person left. Resolves to its first server key, which is shown only then.
   */
  save: (answers: NewProperty) => Promise<string | undefined>;
  savePolicy: (policy: PolicyBody) => Promise<void>;
  /** Another server key. */
  createKey: () => Promise<string>;
}

const NONE: readonly SetupProperty[] = [];

/**
 * The site or app a setup is about, and whether to ask at all: a project that has one is in use
 * already, unless this setup created it before the person left it. Opened again from the settings,
 * it is about the one the address names (`?property=`), else the first by name.
 */
export function useSetupProperty({
  module,
  again,
  project,
  onNotNeeded,
}: SetupPropertyOptions): SetupPropertyState {
  const { api } = useShellServices();
  const list = useQuery(setupPropertiesQuery(api));
  const search: Record<string, unknown> = useRouterState({ select: (s) => s.location.search });
  const [slug, setSlug] = useState<unknown>(() =>
    again ? search['property'] : startedSetup(project, module)['property'],
  );
  const [asked, setAsked] = useState(again);
  const all = list.data?.items ?? NONE;
  const here = useMemo(() => all.filter((p) => isOfProject(p, project)), [all, project]);
  const { makes, used } = MODULES[module];
  const own = useMemo(
    () => here.filter((p) => p.kind === makes).sort((a, b) => a.name.localeCompare(b.name)),
    [here, makes],
  );
  const property = own.find((p) => p.slug === slug) ?? (again ? own[0] : undefined);

  // Decided once: creating the site in the setup does not end it.
  const inUse =
    property === undefined && here.some((p) => used.some((kind: Kind) => kind === p.kind));
  if (!asked && list.data !== undefined && !inUse) setAsked(true);
  useEffect(() => {
    if (asked) return;
    if (list.isError) onNotNeeded('unknown');
    else if (inUse) onNotNeeded('in_use');
  }, [asked, inUse, list.isError, onNotNeeded]);

  const existing = (): SetupProperty => {
    if (property === undefined) throw new Error('The address comes first');
    return property;
  };
  return {
    asked: asked && !list.isPending,
    property,
    here,
    save: async (answers) => {
      if (property !== undefined) {
        await changeProperty(api, all, property, answers);
        return undefined;
      }
      const made = await createProperty(api, all, answers);
      noteStarted(project, module, { property: made.property.slug });
      setSlug(made.property.slug);
      return made.write_key.secret;
    },
    savePolicy: (policy) => savePolicy(api, existing(), policy),
    createKey: () => createServerKey(api, existing()),
  };
}
