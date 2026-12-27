import type { Project, RequestType, Theme } from '@wrapt/plugin-panel-sdk';
import { HostError, isAllowedNavigatePath, type HostHandler } from '@wrapt/plugin-panel-sdk/host';
import type { PlatformApi } from '@/data/api';
import { getProjectsState } from '@/shell/projects/store';
import { currentProjectSlug, projectOf } from '@/shell/projects/selectors';
import { createPanelDataHandlers } from './panel-data';

// Leaf imports only (`projects/store`, `projects/selectors`): this file must never reach
// `modules/index.ts` through `@/shell/sdk`.

/** The least and the most a panel may ask for as its height, in pixels. */
export const MIN_PANEL_HEIGHT = 120;
export const MAX_PANEL_HEIGHT = 4000;

export interface PanelHandlerDeps {
  /** The plugin id; `data.*` reaches its own collections only. */
  plugin: string;
  api: PlatformApi;
  /** The resolved theme now. */
  getTheme: () => Theme;
  /** Sets the frame's height, already clamped. */
  setHeight: (height: number) => void;
  /** Goes to a Wrapt path that passed the allow-list. */
  navigate: (path: string) => void;
  /** Called for every request the router hands over: the panel is alive. */
  onRequest: () => void;
}

/** The project of the committed URL while isolation is on, else `null`. Id, slug and name only. */
function currentProject(): Project {
  const state = getProjectsState();
  if (!state.enabled) return null;
  const project = projectOf(state);
  return project === undefined ? null : { id: project.id, slug: project.slug, name: project.name };
}

/**
 * One handler for each request type a panel may send (D3). The router has already checked the
 * nonce, the envelope, the size and the type; these check the payload.
 */
export function createPanelHandlers(deps: PanelHandlerDeps): Record<RequestType, HostHandler> {
  const seen =
    (handler: HostHandler): HostHandler =>
    (payload) => {
      deps.onRequest();
      return handler(payload);
    };
  const data = createPanelDataHandlers(deps.api, deps.plugin, currentProjectSlug);
  return {
    // The panel's first message after the handshake: `seen` marks it connected.
    ready: seen(() => Promise.resolve(null)),
    'theme.get': seen(() => Promise.resolve(deps.getTheme())),
    'project.get': seen(() => Promise.resolve(currentProject())),
    resize: seen((payload) => {
      const height =
        typeof payload === 'object' && payload !== null
          ? (payload as { height?: unknown }).height
          : undefined;
      if (typeof height !== 'number' || !Number.isFinite(height)) {
        return Promise.reject(new HostError('bad_message', 'The height is not a number.'));
      }
      const clamped = Math.min(MAX_PANEL_HEIGHT, Math.max(MIN_PANEL_HEIGHT, Math.round(height)));
      deps.setHeight(clamped);
      return Promise.resolve({ height: clamped });
    }),
    navigate: seen((payload) => {
      const path =
        typeof payload === 'object' && payload !== null
          ? (payload as { path?: unknown }).path
          : undefined;
      if (typeof path !== 'string' || !isAllowedNavigatePath(path)) {
        return Promise.reject(
          new HostError('forbidden_path', 'Only a path inside Wrapt is allowed.'),
        );
      }
      deps.navigate(path);
      return Promise.resolve(null);
    }),
    'data.get': seen(data['data.get']),
    'data.put': seen(data['data.put']),
    'data.delete': seen(data['data.delete']),
    'data.list': seen(data['data.list']),
  };
}
