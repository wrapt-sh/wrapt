import type { Bootstrap } from '@wrapt/api-client/platform';
import type { Role } from './sdk/manifest';

/** The signed-in user as the shell needs it (bootstrap fills this later; a mock until KR3/KR10). */
export interface CurrentUser {
  id: string;
  name: string;
  handle: string;
  role: Role;
  /**
   * Data classes the user holds (ADR-0009), for example `dc:crm.pii`. Only the mock resolver
   * reads this; the real server decides `restricted` itself.
   */
  dataClasses?: readonly string[];
}

/** The shell's user from bootstrap: `display_name` is the name, data classes become `dc:<class>`. */
export function userFromBootstrap(
  bootstrap: Pick<Bootstrap, 'user' | 'role' | 'data_classes'>,
): CurrentUser {
  return {
    id: bootstrap.user.id,
    name: bootstrap.user.display_name,
    handle: bootstrap.user.handle,
    role: bootstrap.role,
    dataClasses: bootstrap.data_classes.map((c) => `dc:${c}`),
  };
}
