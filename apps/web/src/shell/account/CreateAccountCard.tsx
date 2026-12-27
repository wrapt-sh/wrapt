import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery } from '@/shell/setup/queries';
import { AccountCard } from '@/shell/settings/account/AccountCard';
import { WriteGate } from '@/shell/states/WriteGate';
import { CreateAccountDialog } from './CreateAccountDialog';

/**
 * "Create your account" at the top of Settings > My account (mockup `localAccountCard`, OV1b plan
 * D8): shown only while `InstanceView.local_mode` is true, that is, while this Wrapt has no
 * account. Only an admin can read the instance view, and the local owner is one, so the query is
 * off for every other role and the card never shows for them. Creating the account ends local
 * mode: the dialog re-reads the instance view and the card goes away.
 */
export function CreateAccountCard() {
  const { api, user } = useShellServices();
  const [open, setOpen] = useState(false);
  const instance = useQuery({ ...setupInstanceQuery(api), enabled: user.role === 'admin' });
  if (instance.data?.local_mode !== true) return null;
  return (
    <>
      <AccountCard title="Create your account" hint="This Wrapt has no account yet">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-col gap-0.5">
            <span className="text-md font-medium">No account, on this computer</span>
            <span className="text-sm text-fg-2">
              Add people or move Wrapt to a server: first create your account. You will sign in with
              it from then on.
            </span>
          </div>
          <WriteGate>
            {(disabled) => (
              <Button
                variant="primary"
                size="sm"
                disabled={disabled}
                onClick={() => {
                  setOpen(true);
                }}
              >
                Create your account
              </Button>
            )}
          </WriteGate>
        </div>
      </AccountCard>
      <CreateAccountDialog open={open} onOpenChange={setOpen} />
    </>
  );
}
