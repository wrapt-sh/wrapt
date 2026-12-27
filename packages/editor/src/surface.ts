/**
 * The editing surface (ADR-0027 amendment, floating chrome): the text, plus everything the editor
 * draws around it that belongs to the same editing session, namely the selection toolbar with its
 * link field, the slash menu and the `@` and `[[` pickers. Each of those carries this attribute,
 * also the ones rendered in a portal. A host that saves when focus leaves the editor asks
 * `isInsideEditorSurface(event.relatedTarget)` and does not save while the answer is true.
 */
export const EDITOR_SURFACE_ATTRIBUTE = 'data-wrapt-editor-surface';

/**
 * True when `target` is, or sits inside, a Wrapt editor's editing surface. With `surfaceId`
 * (the editor's `surfaceId` prop) only that editor's own surface counts, so a host with another
 * editor on the page does not treat focus moving there as staying inside.
 */
export function isInsideEditorSurface(target: Node | null, surfaceId?: string): boolean {
  if (target === null) return false;
  const element = target instanceof Element ? target : target.parentElement;
  const surface = element?.closest(`[${EDITOR_SURFACE_ATTRIBUTE}]`) ?? null;
  if (surface === null) return false;
  if (surfaceId === undefined || surfaceId === '') return true;
  return surface.getAttribute(EDITOR_SURFACE_ATTRIBUTE) === surfaceId;
}
