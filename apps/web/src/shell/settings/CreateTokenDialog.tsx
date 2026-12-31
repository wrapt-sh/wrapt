import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type { CreatedPat, Page, PatSummary } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Switch,
} from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { moduleIsHere } from '@/shell/plugins/missing';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { tokensQuery } from './queries';
import {
  SCOPE_LEVELS,
  SCOPE_MODULES,
  scopeName,
  TOKEN_DAYS_DEFAULT,
  TOKEN_NAME_MAX,
  validateTokenForm,
  type TokenFormErrors,
} from './scopes';

function serverErrors(error: unknown): TokenFormErrors {
  if (!(error instanceof ApiError)) return {};
  const out: TokenFormErrors = {};
  for (const item of error.problem?.errors ?? []) {
    const message = item.message ?? 'Not accepted.';
    if (item.pointer === '/name') out.name = message;
    else if (item.pointer === '/expires_in_days') out.days = message;
    else if (item.pointer === '/scopes') out.scopes = message;
  }
  return out;
}

/**
 * SHL-FR-83: create a personal access token. The form (name, scopes, expiry), then the token
 * itself, shown once with Copy and a warning; closing the dialog drops it. `step_up_required`
 * shows the shared prompt (plan D18) and keeps the form.
 */
export function CreateTokenDialog({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { api, registry } = useShellServices();
  const queryClient = useQueryClient();
  const stepUp = useStepUp();
  const ids = useId();
  const [name, setName] = useState('');
  const [limited, setLimited] = useState(false);
  const [scopes, setScopes] = useState<ReadonlySet<string>>(new Set());
  const [days, setDays] = useState(String(TOKEN_DAYS_DEFAULT));
  const [submitted, setSubmitted] = useState(false);
  const [created, setCreated] = useState<CreatedPat | null>(null);
  const [copied, setCopied] = useState<'yes' | 'no' | null>(null);

  // The secret lives in this component's state only: no query cache entry, and the mutation is
  // dropped as soon as it settles (`gcTime: 0`) and reset when the dialog closes.
  const create = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn(
      (v: { body: Parameters<typeof api.createToken>[0]; idempotencyKey: string }) =>
        api.createToken(v.body, { idempotencyKey: v.idempotencyKey }),
    ),
  });

  const errors = {
    ...(submitted ? validateTokenForm({ name, limited, scopes, days }) : {}),
    ...serverErrors(create.error),
  };

  const reset = () => {
    setName('');
    setLimited(false);
    setScopes(new Set());
    setDays(String(TOKEN_DAYS_DEFAULT));
    setSubmitted(false);
    setCreated(null);
    setCopied(null);
    create.reset();
    stepUp.dismiss();
  };
  const close = () => {
    reset();
    onOpenChange(false);
  };

  const submit = () => {
    setSubmitted(true);
    if (Object.keys(validateTokenForm({ name, limited, scopes, days })).length > 0) return;
    create.mutate(
      {
        body: {
          name: name.trim(),
          ...(limited ? { scopes: [...scopes].sort() } : {}),
          expires_in_days: Number(days),
        },
        idempotencyKey: newIdempotencyKey(),
      },
      {
        onSuccess: (token) => {
          setCreated(token);
          const key = tokensQuery(api).queryKey;
          queryClient.setQueryData<Page<PatSummary>>(key, (old) =>
            old
              ? {
                  ...old,
                  items: [
                    ...old.items,
                    {
                      id: token.id,
                      name: token.name,
                      scopes: token.scopes,
                      created_at: new Date().toISOString(),
                      expires_at: token.expires_at,
                      last_used_at: null,
                    },
                  ],
                }
              : old,
          );
          void queryClient.invalidateQueries({ queryKey: key });
        },
        onError: (error) => {
          stepUp.handle(error);
        },
      },
    );
  };

  const toggle = (scope: string, on: boolean) => {
    setScopes((current) => {
      const next = new Set(current);
      if (on) next.add(scope);
      else next.delete(scope);
      return next;
    });
  };

  const copy = async (token: string) => {
    try {
      await navigator.clipboard.writeText(token);
      setCopied('yes');
    } catch {
      setCopied('no');
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent>
        {created ? (
          <>
            <DialogHeader>
              <DialogTitle>Token created</DialogTitle>
              <DialogDescription>
                Copy it now. You won&apos;t see it again; if you lose it, create a new one.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <label htmlFor={`${ids}-token`} className="text-sm font-medium text-fg-2">
                Your new token
              </label>
              <Input
                id={`${ids}-token`}
                readOnly
                value={created.token}
                className="font-mono"
                onFocus={(event) => {
                  event.currentTarget.select();
                }}
              />
              <div className="flex items-center gap-2">
                <Button
                  size="sm"
                  onClick={() => {
                    void copy(created.token);
                  }}
                >
                  Copy
                </Button>
                <span role="status" className="text-sm text-fg-2">
                  {copied === 'yes' && 'Copied.'}
                  {copied === 'no' &&
                    'Copying is not available here. Select the token and copy it.'}
                </span>
              </div>
            </DialogBody>
            <DialogFooter>
              <Button variant="primary" onClick={close}>
                Done
              </Button>
            </DialogFooter>
          </>
        ) : (
          <form
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              submit();
            }}
          >
            <DialogHeader>
              <DialogTitle>Create a token</DialogTitle>
              <DialogDescription>
                A personal access token lets the CLI or an agent act as you, within its scopes.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <div className="flex flex-col gap-1">
                <label htmlFor={`${ids}-name`} className="text-sm font-medium text-fg-2">
                  Name
                </label>
                <Input
                  id={`${ids}-name`}
                  value={name}
                  maxLength={TOKEN_NAME_MAX + 20}
                  placeholder="CLI on my laptop"
                  aria-invalid={errors.name ? true : undefined}
                  aria-describedby={errors.name ? `${ids}-name-error` : undefined}
                  onChange={(event) => {
                    setName(event.target.value);
                  }}
                />
                {errors.name && (
                  <p id={`${ids}-name-error`} className="text-sm text-bad-ink">
                    {errors.name}
                  </p>
                )}
              </div>

              <fieldset className="flex flex-col gap-2">
                <legend className="text-sm font-medium text-fg-2">Scopes</legend>
                <div className="flex items-center gap-2">
                  <Switch
                    id={`${ids}-limit`}
                    checked={limited}
                    onCheckedChange={setLimited}
                    aria-label="Limit scopes"
                  />
                  <label htmlFor={`${ids}-limit`} className="text-md">
                    Limit scopes
                  </label>
                </div>
                {limited ? (
                  <div className="flex flex-col gap-1" role="group" aria-label="Scopes">
                    {SCOPE_MODULES.filter((module) => moduleIsHere(module.id, registry)).map(
                      (module) => (
                        <div key={module.id} className="flex items-center justify-between gap-3">
                          <span className="text-md">{module.label}</span>
                          <span className="flex items-center gap-4">
                            {SCOPE_LEVELS.map((level) => {
                              const scope = scopeName(module.id, level);
                              return (
                                <span key={level} className="flex items-center gap-1.5 text-sm">
                                  <Switch
                                    id={`${ids}-${scope}`}
                                    checked={scopes.has(scope)}
                                    onCheckedChange={(on) => {
                                      toggle(scope, on);
                                    }}
                                    aria-label={scope}
                                  />
                                  <label htmlFor={`${ids}-${scope}`} className="capitalize">
                                    {level}
                                  </label>
                                </span>
                              );
                            })}
                          </span>
                        </div>
                      ),
                    )}
                    {errors.scopes && <p className="text-sm text-bad-ink">{errors.scopes}</p>}
                  </div>
                ) : (
                  <p className="text-sm text-fg-2">
                    The <code>cli</code> default: every module, read and write.
                  </p>
                )}
              </fieldset>

              <div className="flex flex-col gap-1">
                <label htmlFor={`${ids}-days`} className="text-sm font-medium text-fg-2">
                  Expires in (days)
                </label>
                <Input
                  id={`${ids}-days`}
                  inputMode="numeric"
                  value={days}
                  aria-invalid={errors.days ? true : undefined}
                  aria-describedby={errors.days ? `${ids}-days-error` : `${ids}-days-hint`}
                  onChange={(event) => {
                    setDays(event.target.value);
                  }}
                />
                {errors.days ? (
                  <p id={`${ids}-days-error`} className="text-sm text-bad-ink">
                    {errors.days}
                  </p>
                ) : (
                  <p id={`${ids}-days-hint`} className="text-sm text-fg-2">
                    1 to 365. The default is 90.
                  </p>
                )}
              </div>

              {stepUp.prompt}
              {create.isError &&
                !isStepUpRequired(create.error) &&
                Object.keys(serverErrors(create.error)).length === 0 && (
                  <p role="alert" className="text-md text-bad-ink">
                    {writeErrorMessage(create.error, 'create the token')}
                  </p>
                )}
            </DialogBody>
            <DialogFooter>
              <Button type="button" onClick={close}>
                Cancel
              </Button>
              <WriteGate>
                {(disabled) => (
                  <Button type="submit" variant="primary" disabled={disabled || create.isPending}>
                    {create.isPending ? 'Creating…' : 'Create token'}
                  </Button>
                )}
              </WriteGate>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
