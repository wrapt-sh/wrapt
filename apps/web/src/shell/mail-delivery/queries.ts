import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { invalidateSetup } from '@/shell/setup/queries';
import {
  fetchMailDelivery,
  saveMailDelivery,
  sendMailTest,
  type MailPatchFields,
  type MailStatus,
  type MailTestResult,
} from './api';

/** Key: `['shell','aux','mail-delivery']`. Read again on every visit. */
export const mailDeliveryQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MailStatus>({
    module: 'shell',
    name: 'mail-delivery',
    fetch: (signal) => fetchMailDelivery(api, signal),
  }),
  staleTime: 0,
});

/** The variable of `useSaveMailDelivery`: the version the form was read at, and the fields. */
export interface MailSave {
  version: number;
  fields: MailPatchFields;
}

/** Saves the settings. Settles by reading them again, so a stale save loads the latest. */
export function useSaveMailDelivery() {
  const { api } = useShellServices();
  return useMutation<MailStatus, Error, MailSave>({
    mutationFn: guardedMutationFn((save: MailSave) =>
      saveMailDelivery(api, save.version, save.fields, newIdempotencyKey()),
    ),
    retry: false,
    onSettled: () => {
      void invalidateQueries({ queryKey: mailDeliveryQuery(api).queryKey });
      // The checklist's Email item is done once the settings are saved.
      void invalidateSetup(api);
    },
  });
}

/** Sends the test message to the signed-in administrator. */
export function useSendMailTest() {
  const { api } = useShellServices();
  return useMutation<MailTestResult>({
    mutationFn: guardedMutationFn(() => sendMailTest(api, newIdempotencyKey())),
    retry: false,
  });
}
