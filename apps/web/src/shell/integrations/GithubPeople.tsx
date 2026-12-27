import { Avatar, Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { Connection } from './api';

const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3 first:pl-0';
const TD = 'border-b border-line px-2.5 py-2 align-middle first:pl-0';

/** The people who connected their own GitHub login (provider `github_user`), by owner name. */
export function ownGithubLogins(connections: readonly Connection[]): Connection[] {
  return connections
    .filter((c) => c.provider === 'github_user' && c.scope_kind === 'user' && c.status === 'active')
    .sort((a, b) => (a.owner?.name ?? '').localeCompare(b.owner?.name ?? ''));
}

/**
 * The People list on the organization's GitHub card (mockup `githubPeople`): who connected their
 * own GitHub login. An admin already gets every connection from the connections list. The mockup's
 * "Admin mapping" rows are not shown: the mapping lives in the `tasks.github` setting, which this
 * screen does not read (ADR-0035, plan OB3 D6).
 */
export function GithubPeople({ connections }: { connections: readonly Connection[] }) {
  const own = ownGithubLogins(connections);
  return (
    <>
      {own.length > 0 && (
        <table className="w-full table-fixed border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={`${TH} w-[53%]`}>People</th>
              <th className={`${TH} w-[21%]`}>GitHub login</th>
              <th className={TH}>Source</th>
            </tr>
          </thead>
          <tbody className="[&_tr:last-child_td]:border-b-0">
            {own.map((c) => (
              <tr key={c.id}>
                <td className={TD}>
                  <span className="flex min-w-0 items-center gap-2">
                    <Avatar name={c.owner?.name ?? ''} seed={c.owner?.id ?? c.id} />
                    {c.owner?.name}
                  </span>
                </td>
                <td className={`${TD} font-mono`}>{c.display_name}</td>
                <td className={TD}>
                  <span className="inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
                    Own connection
                  </span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <div className="flex items-start gap-2 rounded-md bg-sunken px-3 py-2 text-[12.5px]">
        <Icon icon={Info} size={14} className="mt-px flex-none text-fg-3" />
        <span>
          People connect their own GitHub login in Settings, My connections. An own connection wins
          over an admin mapping.
        </span>
      </div>
    </>
  );
}
