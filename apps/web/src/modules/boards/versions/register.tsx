import { boardExtensions } from '../canvas/extensions';
import { VersionsPanel } from '../components/shell/VersionsPanel';
import { closeVersions } from './panel-state';

/**
 * Plugs the version history panel into the overlay slot (BD4 T9). `role` is the person's role on
 * the board. Returns the function that takes it out again.
 */
export function registerVersionsExtensions(boardKey: string, role: string | undefined): () => void {
  const off = boardExtensions.overlays.register('versions.panel', () => (
    <VersionsPanel boardKey={boardKey} role={role} />
  ));
  return () => {
    off();
    closeVersions();
  };
}
