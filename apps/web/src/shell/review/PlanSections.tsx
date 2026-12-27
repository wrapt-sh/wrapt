import type { DiffDoc } from './api';

/*
 * The sectioned plan preview of `campaigns.plan` (CM5 A9, mockup `MODALS.cpPlan`): Channels,
 * Messages, Tasks, Links and Measurement plan arrive as `entity_create` fields whose
 * `value_type` is `sections` and whose value is `[{heading, body}]`. The reviewer approves or
 * rejects; editing the plan first is not built (C8 allows edits only for patch and long text).
 */

export type PlanField = Extract<DiffDoc, { class: 'entity_create' }>['fields'][number];

export interface PlanSection {
  heading: string;
  body: string;
}

/** The entries of a `sections` value, or null when the value is not a list at all. */
export function parseSections(value: unknown): PlanSection[] | null {
  if (!Array.isArray(value)) return null;
  const out: PlanSection[] = [];
  for (const item of value as unknown[]) {
    if (typeof item !== 'object' || item === null) continue;
    const { heading, body } = item as { heading?: unknown; body?: unknown };
    const h = typeof heading === 'string' ? heading : '';
    const b = typeof body === 'string' ? body : '';
    if (h === '' && b === '') continue;
    out.push({ heading: h, body: b });
  }
  return out;
}

export function PlanSections({ fields }: { fields: readonly PlanField[] }) {
  return (
    <div role="region" aria-label="Campaign plan" className="flex flex-col gap-5">
      {fields.map((field, index) => {
        const entries = parseSections(field.value);
        return (
          <section
            key={index}
            aria-label={field.label}
            className="flex flex-col gap-2.5 rounded-md border border-line bg-surface p-3"
          >
            <h3 className="text-md font-medium">{field.label}</h3>
            {entries === null ? (
              <p className="whitespace-pre-wrap break-words text-md">
                {typeof field.value === 'string' ? field.value : '—'}
              </p>
            ) : entries.length === 0 ? (
              <p className="text-md text-fg-3">None</p>
            ) : (
              <div className="grid grid-cols-[minmax(0,130px)_minmax(0,1fr)] gap-x-3.5 gap-y-2 text-sm">
                {entries.map((entry, i) =>
                  entry.heading === '' ? (
                    <p key={i} className="col-span-2 whitespace-pre-wrap break-words text-md">
                      {entry.body}
                    </p>
                  ) : (
                    <div key={i} className="contents">
                      <span className="text-fg-3">{entry.heading}</span>
                      <span className="whitespace-pre-wrap break-words text-md">{entry.body}</span>
                    </div>
                  ),
                )}
              </div>
            )}
          </section>
        );
      })}
    </div>
  );
}
