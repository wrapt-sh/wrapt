import { newIdempotencyKey, toApiError, type ApiError } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { notify, usePeek } from '@/shell/sdk';
import { addContact, createPerson } from '../api';
import type { CreatePerson } from '../types';
import { NewPersonDialogView, type NewPersonValues } from './NewPersonDialogView';

const EMAIL = /^[^@\s]+@[^@\s]+\.[^@\s]+$/;

/**
 * A `409` that means the email is already held: the conflict answer has no reason of its own
 * (an archived project or a merged record carry one, or a `project.*` code).
 */
function codeOf(error: ApiError): string {
  const code: unknown = (error.problem as { code?: unknown } | undefined)?.code ?? error.code;
  return typeof code === 'string' ? code : '';
}

export function isHeldEmail(error: ApiError): boolean {
  if (error.status !== 409) return false;
  const problem = error.problem as { reason?: unknown } | undefined;
  const code = codeOf(error);
  return (
    problem?.reason === undefined &&
    !code.startsWith('project') &&
    code !== 'idempotency_in_progress'
  );
}

/**
 * The New person dialog host (mockup MODALS `person`). With a company, one call to the company's
 * contacts creates the person and the link together; without one, the person is created alone.
 * Mounted only while open, so it starts empty every time.
 */
export function NewPersonDialog({
  company,
  onClose,
}: {
  company?: { key: string; name: string } | undefined;
  onClose: () => void;
}) {
  const peek = usePeek();
  const [problem, setProblem] = useState<string>();
  // One key per body: an identical retry keeps it, another body or a final refusal gets a new one.
  const requestKey = useRef(newIdempotencyKey());
  const sentBody = useRef<string | undefined>(undefined);

  const create = useMutation({
    mutationFn: async (v: { body: CreatePerson; company: string | undefined }) =>
      v.company === undefined
        ? await createPerson(v.body, requestKey.current)
        : await addContact(v.company, { person: v.body }, requestKey.current),
    onSuccess: (_created, v) => {
      onClose();
      notify({
        title: `${v.body.full_name} added`,
        ...(v.company === undefined
          ? {}
          : {
              action: {
                label: 'Open company',
                onClick: () => {
                  void peek.open(v.company ?? '');
                },
              },
            }),
      });
    },
    onError: (error, v) => {
      const api = toApiError(error);
      const code = codeOf(api);
      // The first request is still running under this key: keep the key, so a retry replays it
      // instead of creating a second person.
      if (code === 'idempotency_in_progress') {
        setProblem('Still adding this person. Try again in a moment.');
        return;
      }
      if (!api.retryable) {
        requestKey.current = newIdempotencyKey();
        sentBody.current = undefined;
      }
      // An email is personal data: without `dc:crm.pii` the API refuses it with a 403.
      if (isHeldEmail(api)) setProblem('A person with this email already exists.');
      else if (api.status === 403 && v.body.emails !== undefined)
        setProblem(
          'Adding an email needs access to personal data in the CRM. Leave it empty or ask an admin.',
        );
      else setProblem(api.message || 'Could not add the person.');
    },
  });

  const submit = (values: NewPersonValues): void => {
    const name = values.name.trim();
    const email = values.email.trim();
    if (name === '') {
      setProblem('Add the full name.');
      return;
    }
    if (email !== '' && !EMAIL.test(email)) {
      setProblem('The email must look like name@example.com.');
      return;
    }
    setProblem(undefined);
    const body: CreatePerson = {
      full_name: name,
      origin: 'manual',
      ...(email === '' ? {} : { emails: [{ email, primary: true }] }),
    };
    const text = JSON.stringify([body, values.company]);
    if (sentBody.current !== text) {
      requestKey.current = newIdempotencyKey();
      sentBody.current = text;
    }
    create.mutate({ body, company: values.company });
  };

  return (
    <NewPersonDialogView
      initialCompany={company}
      problem={problem}
      pending={create.isPending}
      onSubmit={submit}
      onClose={onClose}
    />
  );
}
