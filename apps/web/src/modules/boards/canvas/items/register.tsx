import { boardExtensions } from '../extensions';
import { EmbedDialog } from './EmbedDialog';

/**
 * Plugs the V1 item parts into the board screen: the embed link dialog (the Embed link tool and
 * Edit URL). Returns the function that takes it out again (the board screen calls it when it
 * closes).
 */
export function registerItemExtensions(): () => void {
  return boardExtensions.overlays.register('items.embed-dialog', (ui) => <EmbedDialog ui={ui} />);
}
