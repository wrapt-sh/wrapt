import { anyRunning, useThreadCounts } from './slot-data';

/** The mockup's `.live` dot in the Threads nav item while any thread is at work. */
export default function ThreadsLiveDot() {
  const counts = useThreadCounts();
  if (!anyRunning(counts)) return null;
  return (
    <span
      role="img"
      aria-label="Agent threads running"
      title="Agent threads running"
      className="size-1.5 rounded-full bg-good shadow-[0_0_0_3px_color-mix(in_oklab,var(--color-good)_22%,transparent)]"
    />
  );
}
