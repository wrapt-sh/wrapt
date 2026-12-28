import { useNavigate } from '@tanstack/react-router';
import { useMemo } from 'react';
import { handOffToHome } from '../home/box-context';
import { Availability, modesKey, useLaunchModes } from '../home/launch-modes';
import { Soft } from '../setup/look/parts';
import { SetupRow } from './parts';
import { keepStep } from './resume';

/** The launch mode that starts a thread (Threads' manifest). */
const THREAD = 'thread';

/**
 * Hands a job to an agent: opens Home's box in "Start a thread" with the text filled in, where the
 * person reads it, picks the repository and starts it. The setup goes on at the same question when
 * they come back. Nothing is shown to somebody who cannot start a thread here.
 */
export function AskAgent({ question, task }: { question: string; task: string }) {
  const navigate = useNavigate();
  const all = useLaunchModes();
  const modes = useMemo(() => all.filter((m) => m.spec.id === THREAD), [all]);
  return (
    <Availability key={modesKey(modes)} modes={modes} done={[]}>
      {(probed) =>
        probed.some((p) => p.availability.available) ? (
          <SetupRow>
            <span>{question}</span>
            <Soft
              onClick={() => {
                keepStep();
                handOffToHome({ mode: THREAD, text: task, pills: [] });
                void navigate({ to: '/' } as never);
              }}
            >
              Ask an agent to do it
            </Soft>
          </SetupRow>
        ) : null
      }
    </Availability>
  );
}
