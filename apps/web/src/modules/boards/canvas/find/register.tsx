import { boardExtensions } from '../extensions';
import { FindBar } from './FindBar';

/**
 * Plugs the find bar into the overlay slot (the `Cmd+F` shortcut sets `ui.find`, the bar reads it).
 * Returns the function that takes it out again (the board screen calls it when it closes).
 */
export function registerFindExtensions(): () => void {
  return boardExtensions.overlays.register('find.bar', (ui) => <FindBar ui={ui} />);
}
