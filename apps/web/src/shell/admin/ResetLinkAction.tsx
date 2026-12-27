import type { AdminUser } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Copy } from 'lucide-react';
import { useState } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import type { StepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { writeErrorMessage } from '@/shell/states/write-error';
import { copyText } from './invites/copy';
import { createResetLink, type PasswordResetLink } from './reset-link';
import { isHidden } from './signin/api';

/**
 * "Create reset link" of a person row (mockup `aa-reset`, ADR-0120 section 9). The link opens in a
 * dialog, once: it is kept in this component's state only (no query cache, the mutation is
 * dropped at once) and is gone when the dialog closes; the next click makes a new one. Needs a
 * recent sign-in (`step_up_required` shows the shared prompt); a `404` means password sign-in is
 * off. The button is always shown: the shell holds no cheap way to know whether password sign-in
 * is on, so the server's answer decides.
 */
export function ResetLinkAction({ user, stepUp }: { user: AdminUser; stepUp: StepUp }) {
  const { api } = useShellServices();
  const write = useWriteState();
  const [link, setLink] = useState<PasswordResetLink | undefined>(undefined);
  // Closing only flips `open`; the link is dropped once the dialog's exit has finished, so Base UI
  // runs its own close sequence instead of losing a mounted popup.
  const [open, setOpen] = useState(false);
  const [message, setMessage] = useState<string | undefined>(undefined);
  const make = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn(() => createResetLink(api, user.id)),
  });

  const create = () => {
    setMessage(undefined);
    make.mutate(undefined, {
      onSuccess: (made) => {
        stepUp.dismiss();
        setLink(made);
        setOpen(true);
        make.reset();
      },
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setMessage(
          isHidden(error)
            ? 'Not available: password sign-in is off, so there is nothing to reset.'
            : writeErrorMessage(error, 'make a reset link'),
        );
      },
    });
  };

  return (
    <>
      <Button
        variant="ghost"
        size="sm"
        aria-label={`Create reset link for ${user.display_name}`}
        disabled={write.disabled || make.isPending}
        onClick={create}
      >
        Create reset link
      </Button>
      {message !== undefined && (
        <p role="alert" className="text-sm text-bad-ink">
          {message}
        </p>
      )}
      {link !== undefined && (
        <Dialog
          open={open}
          onOpenChange={setOpen}
          onOpenChangeComplete={(isOpen) => {
            if (!isOpen) setLink(undefined);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>{`Reset link for ${user.display_name}`}</DialogTitle>
              <DialogDescription>
                Send this link to {user.email}. It lets them choose a new password.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <div className="flex flex-wrap items-center gap-2 rounded-[8px] border border-line bg-surface px-3 py-2.5">
                <code className="min-w-0 flex-1 overflow-x-auto font-mono text-[12px] whitespace-nowrap text-fg">
                  {link.url}
                </code>
                <Button
                  size="sm"
                  onClick={() => {
                    void copyText(link.url).then((copied) => {
                      notify({ title: copied ? 'Link copied' : "Couldn't copy the link" });
                    });
                  }}
                >
                  <Icon icon={Copy} size={13} />
                  Copy link
                </Button>
              </div>
              <p className="mt-2.5 text-[12.5px] text-fg-3">Shown once. Valid for 24 hours.</p>
            </DialogBody>
            <DialogFooter>
              <Button
                variant="primary"
                onClick={() => {
                  setOpen(false);
                }}
              >
                Close
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
