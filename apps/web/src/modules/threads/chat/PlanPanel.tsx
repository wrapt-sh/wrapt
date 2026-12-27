import { Icon } from '@wrapt/ui';
import { Check, ChevronRight, Circle, Loader } from 'lucide-react';
import { useId, useState } from 'react';
import type { PlanItem } from '../types';

const LABEL = { pending: 'Not started', in_progress: 'In progress', completed: 'Done' } as const;

/**
 * The latest plan as a one-line bar ("Plan · 2 of 4 done") at the top of the chat. It is collapsed
 * and does not cover the messages; the button opens the items. Status is text as well as an icon.
 */
export function PlanPanel({ plan }: { plan: PlanItem[] }) {
  const [open, setOpen] = useState(false);
  const listId = useId();
  const done = plan.filter((i) => i.status === 'completed').length;
  return (
    <section
      aria-label="Plan"
      className="rounded-md border border-line bg-surface text-sm"
      hidden={false}
    >
      <button
        type="button"
        aria-expanded={open}
        aria-controls={listId}
        onClick={() => {
          setOpen((v) => !v);
        }}
        className="flex w-full cursor-pointer items-center gap-2 px-3 py-1.5 text-left text-fg-2"
      >
        <Icon
          icon={ChevronRight}
          size={13}
          className={`transition-transform ${open ? 'rotate-90' : ''}`}
        />
        <span>{`Plan · ${String(done)} of ${String(plan.length)} done`}</span>
      </button>
      {open ? (
        <ol id={listId} className="flex flex-col gap-0.5 border-t border-line px-3 py-2">
          {plan.map((item, i) => (
            <li
              key={`${String(i)}-${item.text}`}
              className="flex items-center gap-2"
              data-status={item.status}
            >
              <Icon
                icon={
                  item.status === 'completed'
                    ? Check
                    : item.status === 'in_progress'
                      ? Loader
                      : Circle
                }
                size={13}
                className={item.status === 'completed' ? 'text-good-ink' : 'text-fg-3'}
              />
              <span className={item.status === 'completed' ? 'text-fg-3 line-through' : 'text-fg'}>
                {item.text}
              </span>
              <span className="sr-only">{LABEL[item.status]}</span>
            </li>
          ))}
        </ol>
      ) : null}
    </section>
  );
}
