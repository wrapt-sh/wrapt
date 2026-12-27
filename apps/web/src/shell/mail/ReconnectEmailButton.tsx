import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon, type ButtonProps } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Mail } from 'lucide-react';
import { guardedMutationFn } from '@/data/write-guard';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { connect, reconnect, type WriteResult } from '@/shell/integrations/api';
import { assignLocation, type Redirect } from '@/shell/integrations/location';
import { connectionsQuery } from '@/shell/integrations/queries';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useMailServices } from './services';
import { MAIL_COPY } from './copy';
import { allowedReturnTo, currentReturnPath } from './draftStore';
import { useEmailState } from './useEmailState';

/**
 * Starts Google's consent again with `gmail.send` (the incremental flow of ADR-0110): the person's
 * own Google connection is reconnected with `features: ['email']`, or connected when there is none,
 * and the browser goes to Google. The same button serves the compose dialog, the review card and
 * Settings. `returnTo` is the same-origin path the OAuth return lands on (default: this page).
 */
export function ReconnectEmailButton({
  label = MAIL_COPY.reconnect,
  returnTo,
  onBeforeRedirect,
  redirect = assignLocation,
  variant = 'primary',
  size,
  disabled,
  className,
  icon = true,
}: {
  label?: string;
  returnTo?: string;
  /** Runs just before the browser leaves, for example to keep the text of a draft. */
  onBeforeRedirect?: (returnTo: string) => void;
  redirect?: Redirect;
  variant?: ButtonProps['variant'];
  size?: ButtonProps['size'];
  disabled?: boolean;
  className?: string;
  /** The mail glyph before the label (Settings shows the bare label, like the mockup). */
  icon?: boolean;
}) {
  const { api } = useMailServices();
  const email = useEmailState();
  const mailOn = usePluginEnabled('mail');

  const start = useMutation<WriteResult, Error, string>({
    mutationFn: guardedMutationFn((path: string) => {
      const body = { features: ['email'], return_to: allowedReturnTo(path) };
      const key = newIdempotencyKey();
      return email.connection
        ? reconnect(api, email.connection.id, body, key)
        : connect(api, { provider: 'google', scope_kind: 'user', ...body }, key);
    }),
    retry: false,
    onSuccess: (result, path) => {
      if (result.kind === 'oauth') {
        onBeforeRedirect?.(path);
        redirect(result.start.authorize_url);
        return;
      }
      // Already granted (a connection answered at once): the state refreshes and Send appears.
      void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
    },
    onError: () => {
      notify({ title: 'Could not start the Google sign-in. Try again.' });
    },
  });

  if (!mailOn) return null;
  return (
    <Button
      type="button"
      variant={variant}
      {...(size === undefined ? {} : { size })}
      {...(className === undefined ? {} : { className })}
      disabled={disabled === true || email.isLoading || start.isPending}
      onClick={() => {
        start.mutate(returnTo ?? currentReturnPath());
      }}
    >
      {icon && <Icon icon={Mail} />}
      {label}
    </Button>
  );
}
