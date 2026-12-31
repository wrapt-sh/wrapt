/** A plugin of this repository that is not part of the core. */
export interface FirstPartyPlugin {
  id: string;
  /** The name people know it by. */
  name: string;
  /** The base path of its pages (`/tasks`); `null` when it has none. */
  path: string | null;
  /** The ref prefixes of its entities (`T`). */
  prefixes: readonly string[];
  /** The data classes it uses (`crm.pii`). */
  dataClasses: readonly string[];
}
