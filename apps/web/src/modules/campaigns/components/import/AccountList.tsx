import { Button, Icon, Switch } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useState } from 'react';
import { patchImportAccount, resyncImportAccount } from '../../api';
import { ALL_OFF_TITLE, canResync, RECONNECT_TEXT } from '../../import-model';
import type { AdAccount } from '../../types';
import { actionErrorText } from '../action-error';
import { TablePanel, TD, TH } from '../ListParts';
import { dayText, relativeDay } from './import-format';
import { StatusBadge } from './import-parts';

const BLOCKED_TITLE =
  'Billed in another currency than the company currency, so nothing is imported';

function LastImport({ at }: { at: string | null }) {
  if (at === null) return <span className="text-fg-3">–</span>;
  return (
    <>
      {dayText(at)} <span className="text-fg-3">· {relativeDay(at)}</span>
    </>
  );
}

/**
 * The ad accounts (mockup `cpAdAccounts`): name, platform and platform account id, status,
 * currency, last import, and for admins Resync (on for an active account, disabled with a
 * reconnect hint for one that needs a token) before the on/off switch on one line. A person who is not an admin sees the status as text and no control.
 * The REST's problem (403, 409, 422) is printed under the heading, never swallowed.
 */
export function AccountList({
  accounts,
  platformName,
  admin,
  noneOn,
}: {
  accounts: readonly AdAccount[];
  platformName: (platform: string) => string;
  admin: boolean;
  noneOn: boolean;
}) {
  const [notice, setNotice] = useState<string>();
  const [problem, setProblem] = useState<string>();
  const [busy, setBusy] = useState<string>();

  const toggle = useMutation({
    mutationFn: (input: { account: AdAccount; on: boolean }) =>
      patchImportAccount(input.account.id, { status: input.on ? 'on' : 'off' }),
    onMutate: ({ account }) => {
      setBusy(account.id);
      setProblem(undefined);
      setNotice(undefined);
    },
    onSuccess: (_, { account, on }) => {
      setNotice(
        on
          ? `${account.name} is on. The last 90 days are backfilled`
          : `${account.name} is off. Imported rows stay`,
      );
    },
    onError: (error) => {
      setProblem(actionErrorText(error));
    },
    onSettled: () => {
      setBusy(undefined);
    },
  });

  const resync = useMutation({
    mutationFn: (account: AdAccount) => resyncImportAccount(account.id),
    onMutate: (account) => {
      setBusy(account.id);
      setProblem(undefined);
      setNotice(undefined);
    },
    onSuccess: (_, account) => {
      setNotice(`Resync requested for ${account.name}: the last 90 days are read again`);
    },
    onError: (error) => {
      setProblem(actionErrorText(error));
    },
    onSettled: () => {
      setBusy(undefined);
    },
  });

  return (
    <section aria-labelledby="import-accounts-h" className="flex flex-col gap-2">
      <div className="flex items-baseline gap-2">
        <h3 id="import-accounts-h" className="text-[13px] font-semibold">
          Ad accounts
        </h3>
        <span className="flex-1" />
        <span className="text-fg-3">
          {admin
            ? 'An account imports only when an admin switches it on'
            : 'An admin chooses which accounts are imported'}
        </span>
      </div>
      {noneOn ? (
        <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
          <Icon icon={Info} size={14} />
          <span className="min-w-0 flex-1">
            <b className="font-medium">{ALL_OFF_TITLE}.</b>{' '}
            {admin
              ? 'Switch on the accounts to import; nothing is read or stored for an account nobody chose.'
              : 'An admin chooses the accounts to import; nothing is read or stored for an account nobody chose.'}
          </span>
        </div>
      ) : null}
      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
      {notice ? (
        <p role="status" className="text-[12.5px] text-fg-2">
          {notice}
        </p>
      ) : null}
      <TablePanel>
        <table aria-label="Ad accounts" className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Ad account</th>
              <th className={TH}>Status</th>
              <th className={TH}>Currency</th>
              <th className={TH}>Last import</th>
              {admin ? <th className={`${TH} text-right`}>Import</th> : null}
            </tr>
          </thead>
          <tbody>
            {accounts.map((account) => {
              const on = account.status === 'active';
              const locked = account.status === 'blocked_currency';
              const working = busy === account.id;
              return (
                <tr key={account.id} className="group/row">
                  <td className={TD}>
                    {account.name}{' '}
                    <span className="text-fg-3">
                      · <span>{platformName(account.platform)}</span>{' '}
                      <span className="font-mono">{account.platform_account_id}</span>
                    </span>
                    {account.status === 'needs_reauth' ? (
                      <div className="text-[11.5px] text-fg-3">{RECONNECT_TEXT}</div>
                    ) : account.status_detail !== '' ? (
                      <div className="text-[11.5px] text-fg-3">{account.status_detail}</div>
                    ) : null}
                  </td>
                  <td className={TD}>
                    <StatusBadge status={account.status} />
                  </td>
                  <td className={`${TD} font-mono`}>{account.currency}</td>
                  <td className={TD}>
                    <LastImport at={account.last_success_at} />
                  </td>
                  {admin ? (
                    <td className={`${TD} text-right whitespace-nowrap`}>
                      <span className="inline-flex items-center gap-2.5">
                        {on || account.status === 'needs_reauth' ? (
                          <Button
                            variant="ghost"
                            size="sm"
                            disabled={working || !canResync(account.status)}
                            title={canResync(account.status) ? undefined : RECONNECT_TEXT}
                            onClick={() => {
                              resync.mutate(account);
                            }}
                          >
                            Resync
                          </Button>
                        ) : null}
                        <Switch
                          checked={on}
                          disabled={locked || working}
                          aria-label={`Import ${account.name}`}
                          title={locked ? BLOCKED_TITLE : undefined}
                          onCheckedChange={(next) => {
                            toggle.mutate({ account, on: next });
                          }}
                        />
                      </span>
                    </td>
                  ) : null}
                </tr>
              );
            })}
          </tbody>
        </table>
      </TablePanel>
    </section>
  );
}
