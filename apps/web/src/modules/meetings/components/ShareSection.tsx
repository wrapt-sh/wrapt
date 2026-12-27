import { Button, Icon, cn } from '@wrapt/ui';
import { Lock, Plus, X } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { ProjectChip, useCurrentProject, useProjects } from '@/shell/sdk';
import { useMeetingWrites } from '../hooks/useMeetingWrites';
import type { MeetingDetail } from '../types';

/**
 * The Project section of the details rail (mockup `meetingShare()`, PJ4S, ADR-0112): the home
 * project, the projects the meeting is shared with (a person who may edit the meeting takes a
 * share back with the x), and a Share menu of the person's other projects. A project where
 * Meetings is off is listed but cannot be chosen; a restricted (private) meeting cannot be shared;
 * from a project other than the home one the section only shows where the meeting lives.
 * Renders nothing while projects are off (isolation), so nothing changes there.
 */
export function ShareSection({ meeting }: { meeting: MeetingDetail }) {
  const { enabled, projects } = useProjects();
  const current = useCurrentProject();
  const writes = useMeetingWrites(meeting.key);
  const headingId = useId();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const card = useRef<HTMLDivElement>(null);
  const close = (): void => {
    setOpen(false);
    trigger.current?.focus();
  };
  // The first enabled item takes focus on open; a click outside closes the card.
  useEffect(() => {
    if (!open) return;
    card.current?.querySelector<HTMLElement>('button:not(:disabled)')?.focus();
    const away = (e: PointerEvent): void => {
      const t = e.target as Node;
      if (!card.current?.contains(t) && !trigger.current?.contains(t)) setOpen(false);
    };
    document.addEventListener('pointerdown', away);
    return () => {
      document.removeEventListener('pointerdown', away);
    };
  }, [open]);
  const home = meeting.project;
  if (!enabled || !home) return null;

  const shared = meeting.shared_projects ?? [];
  const fromOther = current !== undefined && current.slug !== home.slug;
  const restricted = meeting.private;
  const may = meeting.capabilities.edit && !fromOther && !restricted;
  const targets = projects.filter(
    (p) => p.slug !== home.slug && !shared.some((s) => s.slug === p.slug),
  );
  const first = shared[0];

  return (
    <section aria-labelledby={headingId}>
      <h3
        id={headingId}
        className="mb-1.75 flex items-center text-2xs font-medium tracking-eyebrow text-fg-3 uppercase"
      >
        <span>
          Project
          {shared.length > 0 && (
            <>
              {' '}
              <span className="font-mono">+{shared.length}</span>
            </>
          )}
        </span>
        {may && (
          <Button
            ref={trigger}
            size="sm"
            variant="ghost"
            className="-my-1 ml-1.5 normal-case"
            disabled={writes.pending}
            aria-haspopup="menu"
            aria-expanded={open}
            onClick={() => {
              setOpen((o) => !o);
            }}
          >
            <Icon icon={Plus} size={12} />
            Share
          </Button>
        )}
      </h3>
      {may && open && (
        <div
          ref={card}
          role="menu"
          tabIndex={-1}
          aria-label="Share with a project"
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              e.stopPropagation();
              close();
            }
          }}
          className="mb-1.5 rounded-md border border-line-2 bg-surface p-1 text-fg shadow-md"
        >
          {targets.length === 0 ? (
            <div className="px-2 py-1.5 text-sm text-fg-3">No other project to share with</div>
          ) : (
            targets.map((p) => {
              const on = p.modules.find((m) => m.id === 'meetings')?.enabled !== false;
              return (
                <button
                  key={p.slug}
                  type="button"
                  role="menuitem"
                  disabled={!on}
                  aria-disabled={!on}
                  title={on ? undefined : `Meetings is off in ${p.name}`}
                  onClick={() => {
                    close();
                    void writes.share(p.slug);
                  }}
                  className={cn(
                    'flex h-7 w-full items-center gap-2 rounded-sm px-2 text-left text-sm',
                    'hover:bg-hover focus-visible:bg-hover focus-visible:outline-none',
                    'disabled:opacity-60 disabled:hover:bg-transparent',
                  )}
                >
                  <ProjectChip slug={p.slug} name={p.name} />
                  {!on && <span className="ml-auto text-fg-3">Meetings is off</span>}
                </button>
              );
            })
          )}
        </div>
      )}
      <div className="flex min-w-0 items-center gap-2 text-sm">
        <ProjectChip slug={home.slug} name={home.name} />
        <span className="ml-auto whitespace-nowrap text-fg-3">
          {fromOther ? 'Shared with this project' : 'Home project'}
        </span>
      </div>
      {restricted && (
        <p className="mt-1.5 flex items-start gap-1.5 text-xs text-fg-3">
          <Icon icon={Lock} size={12} className="mt-0.5" />
          <span>
            A restricted meeting is visible only to the people on it, so it cannot be shared with a
            project.
          </span>
        </p>
      )}
      {shared.length > 0 && (
        <ul aria-label="Shared with" className="mt-1.5 flex flex-col gap-1">
          {shared.map((p) => (
            <li key={p.slug} className="flex min-w-0 items-center gap-2 text-sm">
              <ProjectChip slug={p.slug} name={p.name} />
              {may && (
                <button
                  type="button"
                  aria-label={`Stop sharing with ${p.name}`}
                  title={`Stop sharing with ${p.name}`}
                  disabled={writes.pending}
                  onClick={() => {
                    void writes.unshare(p.slug);
                  }}
                  className={cn(
                    'ml-auto inline-flex size-5 items-center justify-center rounded-sm text-fg-3',
                    'hover:bg-hover hover:text-fg disabled:opacity-50',
                  )}
                >
                  <Icon icon={X} size={12} />
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
      {first && (
        <p className="mt-1.5 text-xs text-fg-3">
          Members of {shared.length > 1 ? 'these projects' : first.name} can read this meeting. It
          stays in {home.name}.
        </p>
      )}
      {!first && !restricted && (
        <p className="mt-1.5 text-xs text-fg-3">
          Only {home.name} can see this meeting.
          {may ? ' Share it to let another project read it.' : ''}
        </p>
      )}
      {writes.notice && (
        <p role="alert" className="mt-1.5 text-xs text-bad-ink">
          {writes.notice.text}
        </p>
      )}
    </section>
  );
}
