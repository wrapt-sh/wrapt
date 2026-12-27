import { useCallback, useRef, useState, type ReactNode } from 'react';
import { isAccountRequired } from './api';
import { CreateAccountDialog } from './CreateAccountDialog';

export interface AccountRequired {
  /**
   * For a mutation's `onError`: when `error` is `409 account_required`, opens the dialog and
   * returns true. After the account is created, `retry` (when given) repeats the action.
   */
  handle: (error: unknown, retry?: () => void) => boolean;
  /** Opens the dialog directly (the first-invite checklist's Create your account); `after` runs once the account exists. */
  open: (after?: () => void) => void;
  /** The dialog; render it once, next to the action it serves. */
  dialog: ReactNode;
}

/**
 * The "account required" flow (OV1b plan D8): the invite form, the sign-up mode control and the
 * Settings password form are refused with `409 account_required` while Wrapt has no account. The
 * password form passes no `retry`: the new account has its password.
 */
export function useAccountRequired(): AccountRequired {
  const [open, setOpen] = useState(false);
  const retry = useRef<(() => void) | undefined>(undefined);

  const handle = useCallback((error: unknown, again?: () => void) => {
    if (!isAccountRequired(error)) return false;
    retry.current = again;
    setOpen(true);
    return true;
  }, []);

  const show = useCallback((after?: () => void) => {
    retry.current = after;
    setOpen(true);
  }, []);

  return {
    handle,
    open: show,
    dialog: (
      <CreateAccountDialog
        open={open}
        onOpenChange={setOpen}
        onCreated={() => {
          const again = retry.current;
          retry.current = undefined;
          again?.();
        }}
      />
    ),
  };
}
