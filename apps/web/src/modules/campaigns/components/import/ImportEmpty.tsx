import { NO_CONNECTOR_TEXT, NO_CONNECTOR_TITLE } from '../../import-model';
import { AdminLink } from './import-parts';

/**
 * The page with no ad connector at all (mockup `cpImport`, state "none"): one calm empty state.
 * Admins get the two places to go; everyone else reads the sentence that names the admin.
 */
export function ImportEmpty({ admin }: { admin: boolean }) {
  return (
    <div className="flex flex-col items-center gap-1.5 px-4 py-12 text-center">
      <b className="font-medium">{NO_CONNECTOR_TITLE}</b>
      <p className="max-w-130 text-md text-fg-3">{NO_CONNECTOR_TEXT}</p>
      {admin ? (
        <p className="flex gap-2 text-md text-fg-3">
          <AdminLink section="plugins">Admin, Plugins</AdminLink>
          <span aria-hidden="true">·</span>
          <AdminLink section="integrations">Admin, Integrations</AdminLink>
        </p>
      ) : null}
    </div>
  );
}
