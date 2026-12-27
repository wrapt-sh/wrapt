import type { RunnerPairing, RunnerProfile } from '@wrapt/api-client/platform';
import { Button } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { lazy, Suspense, useState, type ReactNode } from 'react';
import { notify, PersonName, useStepUp } from '@/shell/sdk';
import { Section } from '../context/Section';
import { cancelPairing } from './requests';
import { pairingRefusal } from './runner-copy';
import { linkNote, linkText } from './link-format';
import { Code, Facts, Fingerprint } from './PairingParts';
import { Note } from './RunnerParts';
import { skillDay } from './skill-md';
import { usePairingWrite } from './use-pairings';

const PairDialog = lazy(() =>
  import('./PairMachineDialog').then((m) => ({ default: m.PairMachineDialog })),
);

/**
 * The pairing of a runner in its drawer (OV4b, mockup `drawerRunner`). A new machine waiting for
 * its fingerprint is "Pairing"; a machine replacing the controller of a runner is "New
 * controller"; a confirmed one is "Paired machine". `pairing` is the full record from the
 * pairings list; the profile's own summary is enough to show the fingerprint while it loads.
 */
export function PairingSection({
  runner,
  pairing,
}: {
  runner: RunnerProfile;
  pairing: RunnerPairing | undefined;
}) {
  const summary = runner.pairing;
  const stepUp = useStepUp();
  const [failure, setFailure] = useState<string | null>(null);
  const [reviewing, setReviewing] = useState(false);
  const cancel = usePairingWrite(
    (id: string) => cancelPairing(id),
    () => {
      notify({ title: 'Pairing cancelled' });
    },
  );
  if (summary == null) return null;
  const fingerprint = pairing?.fingerprint ?? summary.fingerprint;
  const hostname = pairing?.hostname ?? summary.hostname;

  if (summary.state === 'confirmed') {
    const by = pairing?.confirmed_by;
    const at = summary.confirmed_at ?? pairing?.confirmed_at;
    const link = pairing?.link ?? summary.link;
    const note = linkNote(link);
    return (
      <Section title="Paired machine">
        <div className="flex flex-col gap-2">
          <Facts
            rows={[
              ['Fingerprint', <Fingerprint value={fingerprint} />],
              ['Hostname', <Code>{hostname}</Code>],
              [
                'Confirmed by',
                <>
                  {by == null ? 'an administrator' : <PersonName userId={by} />}
                  {at == null ? '' : ` on ${skillDay(at)}`}
                </>,
              ],
              ...(link
                ? [
                    [
                      'Connection',
                      link.direction === 'wrapt_dials' ? (
                        <>
                          Wrapt dials {link.address ? <Code>{link.address}</Code> : 'the machine'}
                        </>
                      ) : (
                        'The runner dials Wrapt'
                      ),
                    ] as [string, ReactNode],
                    ['Link', linkText(link)] as [string, ReactNode],
                  ]
                : []),
            ]}
          />
          {note ? (
            <Note icon={Info} warn>
              {note.lead ? <b>{note.lead} </b> : null}
              {note.rest}
            </Note>
          ) : null}
        </div>
      </Section>
    );
  }
  if (summary.state !== 'pending') return null;

  const adopting = pairing?.adopting === true;
  const created = pairing?.created_by;
  const onCancel = () => {
    setFailure(null);
    stepUp.dismiss();
    cancel.mutate(summary.id, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setFailure(pairingRefusal(error, 'Could not cancel the pairing.'));
      },
    });
  };
  return (
    <Section title={adopting ? 'New controller' : 'Pairing'}>
      <div className="flex flex-col gap-2">
        {adopting ? (
          <Note icon={Info} warn>
            <b>A new machine is replacing this runner’s controller.</b> Until you confirm it, the
            current controller keeps serving it.
          </Note>
        ) : null}
        <Facts
          rows={[
            ['Fingerprint', <Fingerprint value={fingerprint} />],
            ['Hostname', <Code>{hostname}</Code>],
            ...(pairing?.address == null
              ? []
              : [['Address', <Code>{pairing.address}</Code>] as [string, ReactNode]]),
            ...(pairing === undefined
              ? []
              : [
                  [
                    'Paired',
                    <>
                      {`${skillDay(pairing.created_at)} by `}
                      {created == null ? 'an administrator' : <PersonName userId={created} />}
                    </>,
                  ] as [string, ReactNode],
                ]),
          ]}
        />
        {adopting ? null : (
          <Note icon={Info} warn>
            Confirm the machine’s fingerprint first.
          </Note>
        )}
        {failure ? (
          <Note icon={Info} alert warn>
            {failure}
          </Note>
        ) : null}
        {stepUp.prompt}
        <div className="flex items-center gap-2">
          <span className="flex-1" />
          <Button size="sm" disabled={cancel.isPending} onClick={onCancel}>
            Cancel pairing
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={pairing === undefined}
            onClick={() => {
              setReviewing(true);
            }}
          >
            Confirm fingerprint
          </Button>
        </div>
      </div>
      {reviewing && pairing ? (
        <Suspense fallback={null}>
          <PairDialog
            review={pairing}
            onClose={() => {
              setReviewing(false);
            }}
          />
        </Suspense>
      ) : null}
    </Section>
  );
}
