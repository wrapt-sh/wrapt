import { useCallback, useEffect, useLayoutEffect, useRef } from 'react';
import { useHomeBox } from '@/shell/home/box-context';
import type { LaunchControlsProps } from '@/shell/sdk/manifest';
import { useAskSession } from './session';

/**
 * The Ask mode's part of the box (plan E1, HL6; mockup `lpBox` in Ask mode): no chips, only the
 * send. The box's text is the question and its pills are the question's `context` (plan E3, E5).
 * A sent question leaves the box (the pills stay, so a follow-up reads them too); a refused one
 * stays in it, and the answer card says why. Send waits while a turn runs, after the fifth
 * follow-up and while the hour's questions are used up.
 */
export function AskControls({ text, pills, setSubmit, setNotice }: LaunchControlsProps) {
  const session = useAskSession();
  const box = useHomeBox();
  const question = text.trim();

  const submit = (): void => {
    if (!session || question === '' || session.blocked || session.sending) return;
    void session
      .send(
        question,
        pills.map((p) => p.ref),
      )
      .then((taken) => {
        if (taken) box.setText('');
      });
  };
  // The box calls a stable send that runs the latest closure.
  const latest = useRef(submit);
  useLayoutEffect(() => {
    latest.current = submit;
  });
  const stableSend = useCallback(() => {
    latest.current();
  }, []);

  const ready = session !== undefined && question !== '' && !session.blocked;
  const pending = session?.sending === true;
  useEffect(() => {
    setSubmit({ ready, pending, send: stableSend });
  }, [ready, pending, stableSend, setSubmit]);
  useEffect(
    () => () => {
      setSubmit(null);
      setNotice(null);
    },
    [setSubmit, setNotice],
  );
  return null;
}
