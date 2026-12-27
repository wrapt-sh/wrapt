import './data/legacy-storage-boot';
import '@wrapt/ui/styles.css';
import { boot } from './boot/boot';
import { createPersistenceStep } from './data/persistence-step';
import { createRealtimeStep } from './data/realtime';

// The sequence (bootstrap, session, theme, persistence, services, realtime, router, render) lives
// in `boot/boot.ts`. The persisted cache is restored before the realtime client connects.
void boot({
  persistence: createPersistenceStep(),
  realtime: createRealtimeStep(),
  devSeed: true,
});
