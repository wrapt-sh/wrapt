import { useEffect, useRef, useState } from 'react';
import { localSetupBridge } from '@/boot/desktop';
import type { PlatformApi } from '@/data/api';
import { PlainNotFound } from '@/shell/frame/NotFound';
import { runLocalSetup, type LocalSetupRun } from './local-setup';

export interface LocalSetupPageProps {
  api: PlatformApi;
  /** Tests: the work (default {@link runLocalSetup}). */
  run?: (run: LocalSetupRun) => Promise<void>;
}

type Phase = 'asking' | 'running' | 'absent';

/**
 * `/setup/local` (OV3b D2): the page the desktop app loads, hidden, in the webview of a new Wrapt
 * on this Mac once its server is ready. It takes the answers the app asked for (`take_local_setup`,
 * once) and finishes setup with them ({@link runLocalSetup}); the app's own screen shows the
 * steps, so this page shows nothing meaningful. Outside the desktop app, or when the app has no
 * answers for it (a reload, another webview), it is the app's ordinary Not found page. It starts
 * with no session: the owner it creates signs this webview in.
 */
export function LocalSetupPage({ api, run = runLocalSetup }: LocalSetupPageProps) {
  const [phase, setPhase] = useState<Phase>(() =>
    localSetupBridge() === null ? 'absent' : 'asking',
  );
  // The answers are handed out once: the work starts once per page, whatever the effect does.
  const started = useRef(false);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    const bridge = localSetupBridge();
    if (bridge === null) return;
    void (async () => {
      const answers = await bridge.take();
      if (answers === null) {
        setPhase('absent');
        return;
      }
      setPhase('running');
      await run({ api, bridge, answers });
    })();
  }, [api, run]);

  if (phase === 'absent') return <PlainNotFound />;
  return (
    <main className="flex min-h-screen items-center justify-center bg-bg">
      <p role="status" className="m-0 text-[13px] text-fg-3">
        Setting up Wrapt…
      </p>
    </main>
  );
}
