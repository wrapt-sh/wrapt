import { Pill } from '@wrapt/ui';
import { capacityLine, pillLabel, pillTone } from '../format';
import type { Thread } from '../types';

type PillSource = Pick<Thread, 'pill'> & {
  waiting_reason?: Thread['waiting_reason'];
  capacity_resumes_at?: Thread['capacity_resumes_at'];
};

/** The status pill of a thread (PRD-04 section 6): the label says it; the colour only helps. */
export function StatusPill({ thread, className }: { thread: PillSource; className?: string }) {
  const tone = pillTone(thread);
  const hint = capacityLine(thread);
  const title = hint ? { title: hint } : {};
  if (tone === 'bad') {
    return (
      <Pill variant="neutral" className={`text-bad-ink ${className ?? ''}`} {...title}>
        <span aria-hidden="true" className="size-1.5 rounded-full bg-bad" />
        {pillLabel(thread)}
      </Pill>
    );
  }
  return (
    <Pill variant={tone} {...(className ? { className } : {})} {...title}>
      {pillLabel(thread)}
    </Pill>
  );
}
