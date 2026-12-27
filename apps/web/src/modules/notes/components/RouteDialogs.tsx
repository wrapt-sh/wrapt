import { useNavigate } from '@tanstack/react-router';
import { z } from 'zod';
import { attachTarget } from '../attach-target';
import { AttachPageDialog, NewPageDialog } from './LazyDialogs';

// `?new=1` (the "New page" command) opens the new-page dialog; the router reads `1` as a number.
// `space` and `parent` preselect the place, `attach` is a ref the new page is attached to.
// `?attach=T-1` without `new` opens the dialog that attaches an existing page to that ref. The
// params work on `/notes` (which hands over to a page, keeping them) and on every page.
export const dialogSearchSchema = z.object({
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true)])
    .transform(() => true as const)
    .optional()
    .catch(undefined),
  space: z.string().min(1).optional().catch(undefined),
  parent: z.string().min(1).optional().catch(undefined),
  attach: z.string().min(1).optional().catch(undefined),
});

export type DialogSearch = z.infer<typeof dialogSearchSchema>;

/** The dialogs the search asks for; closing one clears the search (a replace). */
export function RouteDialogs({ search, pageKey }: { search: DialogSearch; pageKey?: string }) {
  const navigate = useNavigate();
  const close = () => {
    if (pageKey === undefined) void navigate({ to: '/notes', search: {}, replace: true });
    else void navigate({ to: '/notes/$key', params: { key: pageKey }, search: {}, replace: true });
  };
  // `attach` alone (without `new`) asks which page to attach to that ref (D13).
  const attachTo = search.new === true ? null : attachTarget(search.attach);
  return (
    <>
      {search.new === true && (
        <NewPageDialog
          space={search.space}
          parent={search.parent}
          attach={search.attach}
          onClose={close}
        />
      )}
      {attachTo !== null && <AttachPageDialog target={attachTo} onClose={close} />}
    </>
  );
}
