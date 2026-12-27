import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { notify, useCurrentUser, usePeek } from '@/shell/sdk';
import { createCompany, existingOf, pipelineQuery, resolveQuery } from '../api';
import type { CreateCompany, EntityRef } from '../types';
import { NewCompanyDialogView, type NewCompanyValues } from './NewCompanyDialogView';

/** The registrable part of what was typed: `https://www.example.com/pricing` gives `example.com`. */
export function domainOf(typed: string): string {
  const text = typed.trim().toLowerCase();
  if (text === '') return '';
  try {
    const host = new URL(text.includes('://') ? text : `https://${text}`).hostname;
    return host.replace(/^www\./, '');
  } catch {
    return '';
  }
}

/** Typed text after `delay` ms of quiet (the live duplicate check does not fire per keystroke). */
function useDebounced(value: string, delay: number): string {
  const [debounced, setDebounced] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebounced(value);
    }, delay);
    return () => {
      clearTimeout(timer);
    };
  }, [value, delay]);
  return debounced;
}

const looksLikeDomain = (domain: string): boolean => /^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(domain);

/**
 * The New company dialog (S6, mockup MODALS `company`): name, website and the Stage, Owner and
 * Seats pills. "Add company" creates the company and its deal in Inbound, or in the picked
 * stage (`stage` is the column whose "+ Add" opened the dialog). A website that is already in the
 * CRM, found live while typing or by the `409` on create, is answered with "Already in the CRM as
 * <company> Open". The window is mounted only while open, so it starts empty every time.
 */
export function NewCompanyDialog({
  open,
  stage,
  onOpenChange,
}: {
  open: boolean;
  stage?: string | undefined;
  onOpenChange?: (open: boolean) => void;
}) {
  const peek = usePeek();
  const user = useCurrentUser();
  const pipeline = useQuery({ ...pipelineQuery(), enabled: open });
  const [website, setWebsite] = useState('');
  const [problem, setProblem] = useState<string>();
  // The key stands for one body: an identical retry keeps it, another body or a refusal that
  // retrying cannot change (the backend caches those answers under the key) gets a new one.
  const requestKey = useRef(newIdempotencyKey());
  const sentBody = useRef<string | undefined>(undefined);
  const [conflict, setConflict] = useState<string>();

  const domain = domainOf(website);
  const typed = useDebounced(looksLikeDomain(domain) ? domain : '', 350);
  const live = useQuery({ ...resolveQuery(typed), enabled: open && typed !== '' });
  const found: EntityRef | undefined =
    typed === domain ? (live.data?.company ?? undefined) : undefined;
  const existing: { key: string; name?: string } | undefined =
    found ?? (conflict ? { key: conflict } : undefined);

  const close = (): void => {
    requestKey.current = newIdempotencyKey();
    sentBody.current = undefined;
    setWebsite('');
    setProblem(undefined);
    setConflict(undefined);
    onOpenChange?.(false);
  };

  const create = useMutation({
    mutationFn: (body: CreateCompany) => createCompany(body, requestKey.current),
    onSuccess: (company) => {
      const where = company.deal?.stage_name ?? 'Inbound';
      close();
      notify({
        title: `${company.name} added to ${where}`,
        action: {
          label: 'Open',
          onClick: () => {
            void peek.open(company.key);
          },
        },
      });
    },
    onError: (error) => {
      if (!toApiError(error).retryable) {
        requestKey.current = newIdempotencyKey();
        sentBody.current = undefined;
      }
      const other = existingOf(toApiError(error));
      if (other) setConflict(other);
      else setProblem(toApiError(error).message || 'Could not add the company.');
    },
  });

  const submit = (values: NewCompanyValues): void => {
    if (values.name.trim() === '') {
      setProblem('Add the company name.');
      return;
    }
    setProblem(undefined);
    setConflict(undefined);
    const count = Number(values.seats);
    const body: CreateCompany = {
      name: values.name.trim(),
      ...(values.website.trim() === '' ? {} : { website: values.website.trim() }),
      source: 'Added manually',
      origin: 'manual',
      owner_id: values.ownerId,
      ...(values.seats.trim() !== '' && Number.isFinite(count) && count > 0
        ? { custom: { seats: Math.round(count) } }
        : {}),
      deal: { stage: values.stage },
    };
    const text = JSON.stringify(body);
    if (sentBody.current !== text) {
      requestKey.current = newIdempotencyKey();
      sentBody.current = text;
    }
    create.mutate(body);
  };

  if (!open) return null;
  return (
    <NewCompanyDialogView
      stages={pipeline.data?.stages ?? []}
      initialStage={stage ?? 'inbound'}
      viewer={{ id: user.id, name: user.name }}
      existing={existing}
      problem={problem}
      pending={create.isPending}
      onWebsiteChange={(next) => {
        setWebsite(next);
        setConflict(undefined);
      }}
      onSubmit={submit}
      onOpenExisting={(key) => {
        close();
        void peek.open(key);
      }}
      onClose={close}
    />
  );
}
