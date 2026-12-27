import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { Building2, X } from 'lucide-react';
import { useQuery } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { companyQuery } from '../api';
import { DealPropertyPopover } from './pickers';

/** What the person filled in; the host builds the request from it. */
export interface NewPersonValues {
  name: string;
  /** As typed; empty when not given. */
  email: string;
  /** The company's key, or `undefined` for none. */
  company: string | undefined;
}

export interface NewPersonDialogViewProps {
  /** The company the person is added to: preset when opened from a company. */
  initialCompany?: { key: string; name: string } | undefined;
  /** A refusal or a missing name, shown under the pills. */
  problem?: string | undefined;
  pending?: boolean | undefined;
  onSubmit: (values: NewPersonValues) => void;
  onClose: () => void;
}

/**
 * The New person window (mockup MODALS `person`, like New company): a large borderless name, a
 * one-line email, a quiet hint and a Company pill whose menu opens under the pill.
 */
export function NewPersonDialogView({
  initialCompany,
  problem,
  pending = false,
  onSubmit,
  onClose,
}: NewPersonDialogViewProps) {
  const id = useId();
  const nameInput = useRef<HTMLInputElement>(null);
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [company, setCompany] = useState<{ key: string; name?: string } | undefined>(
    initialCompany,
  );
  // A company picked here is known by its key only; its name comes from the entity read.
  const picked = useQuery({
    ...companyQuery(company?.key ?? ''),
    enabled: company?.name === undefined && company !== undefined,
  });
  const companyName = company?.name ?? picked.data?.name;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        initialFocus={nameInput}
        className="@min-[600px]:w-[min(35rem,calc(100%-2rem))]"
      >
        <DialogHeader className="px-4 pt-3 pr-12">
          <DialogTitle className="text-md font-medium">New person</DialogTitle>
        </DialogHeader>
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            onSubmit({ name, email, company: company?.key });
          }}
        >
          <DialogBody className="gap-1 px-4 py-3">
            <input
              ref={nameInput}
              id={`${id}-name`}
              maxLength={200}
              aria-label="Full name"
              placeholder="Full name"
              autoComplete="off"
              value={name}
              className="h-9 w-full border-0 bg-transparent p-0 text-xl font-semibold text-fg outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent placeholder:text-fg-3"
              onChange={(event) => {
                setName(event.target.value);
              }}
            />
            <input
              id={`${id}-email`}
              aria-label="Email"
              placeholder="Email (optional), e.g. name@example.com"
              autoComplete="off"
              value={email}
              className="w-full border-0 bg-transparent py-1 text-md text-fg outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent placeholder:text-fg-3"
              onChange={(event) => {
                setEmail(event.target.value);
              }}
            />
            <p className="mb-2 text-xs text-fg-3">
              Added to the CRM and the company directory. Calls and mail link to them by email.
            </p>
            <div
              role="group"
              aria-label="Person properties"
              className="flex flex-wrap items-start gap-1.5"
            >
              <DealPropertyPopover
                property="Company"
                value={company?.key}
                onPick={(key) => {
                  setCompany({ key });
                }}
                side="bottom"
                align="start"
              >
                <Button
                  size="sm"
                  type="button"
                  className="h-control-sm max-w-48 gap-1.5 rounded-full px-2.5 text-sm font-normal"
                  aria-label={`Company: ${companyName ?? (company ? 'chosen' : 'none')}`}
                >
                  <Icon icon={Building2} size={14} className="text-fg-3" />
                  <span className={company ? 'truncate' : 'truncate text-fg-2'}>
                    {companyName ?? (company ? 'Company chosen' : 'Company')}
                  </span>
                </Button>
              </DealPropertyPopover>
              {company ? (
                <Button
                  size="sm"
                  type="button"
                  variant="ghost"
                  aria-label="Remove the company"
                  title="Remove the company"
                  onClick={() => {
                    setCompany(undefined);
                  }}
                >
                  <Icon icon={X} size={14} />
                </Button>
              ) : null}
            </div>
            {problem ? (
              <p role="alert" className="mt-1 text-sm text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter className="items-center justify-end gap-2 px-4 pt-2.5 pb-3">
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={pending}>
              Add person
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
