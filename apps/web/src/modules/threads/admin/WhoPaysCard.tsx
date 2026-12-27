import { Button, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import {
  aiPayerQuery,
  formatPayerWhen,
  PayerDialog,
  PAYER_LABEL,
  PERSONAL_SEATS_NOTE,
} from '@/shell/sdk';
import { AdminPanel } from './Frame';

/**
 * Who pays for AI accounts, at the top of Admin > Account pool (mockup `fiWhoPaysCard`): the
 * current choice, who chose it and when, and Change, which opens the same choice as the
 * first-invite checklist in a dialog. The choice is a recorded policy; it never moves a seat.
 */
export function WhoPaysCard() {
  const payer = useQuery(aiPayerQuery());
  const [open, setOpen] = useState(false);
  const view = payer.data;
  const choice = view?.choice ?? null;
  const when = view?.chosen_at ? formatPayerWhen(view.chosen_at) : null;
  const by = view?.chosen_by ?? null;
  let line =
    'Nobody has chosen who pays for the AI accounts. The first invite waits for this choice.';
  if (choice !== null) line = `Chosen${by ? ` by ${by}` : ''}${when ? `, ${when}` : ''}.`;
  return (
    <>
      <AdminPanel
        title="Who pays"
        aside={
          <Button
            size="sm"
            disabled={!view}
            onClick={() => {
              setOpen(true);
            }}
          >
            {choice === null ? 'Choose' : 'Change'}
          </Button>
        }
      >
        <div className="flex flex-col gap-1.5 px-3.5 pb-3.5">
          {payer.isError ? (
            <p className="text-md text-fg-2">Could not load who pays.</p>
          ) : view ? (
            <>
              <div>
                {choice === null ? (
                  <Pill variant="idle">Not chosen yet</Pill>
                ) : (
                  <Pill variant="run">{PAYER_LABEL[choice]}</Pill>
                )}
              </div>
              <p className="text-[12.5px] text-fg-3">
                {line} {PERSONAL_SEATS_NOTE}
              </p>
            </>
          ) : (
            <p className="text-md text-fg-3">Loading…</p>
          )}
        </div>
      </AdminPanel>
      {open ? (
        <PayerDialog
          onClose={() => {
            setOpen(false);
          }}
        />
      ) : null}
    </>
  );
}
