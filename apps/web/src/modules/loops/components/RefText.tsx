import { EntityChip, EntityLink } from '@/shell/sdk';

const LABELLED =
  'inline-flex h-5.5 max-w-full items-center rounded-md border border-line-2 bg-surface px-1.75 align-middle text-sm leading-none whitespace-nowrap text-fg hover:bg-hover';

const REF = /\[\[([^\]|]+)(?:\|([^\]]*))?\]\]/g;

/**
 * One line of agent-written text with its `[[refs]]` as chips (the run summary, D7). Not Markdown:
 * the summary is a single line and stays inline in a table cell.
 */
export function RefText({ text }: { text: string }) {
  const parts: React.ReactNode[] = [];
  let last = 0;
  for (const match of text.matchAll(REF)) {
    const at = match.index;
    if (at > last) parts.push(text.slice(last, at));
    const ref = (match[1] ?? '').trim();
    const label = match[2]?.trim();
    // A labelled ref shows its name, never its key (rule 6); a bare one lets the chip resolve it.
    parts.push(
      label ? (
        <EntityLink key={`${String(at)}-${ref}`} refId={ref} className={LABELLED}>
          <span className="max-w-65 truncate">{label}</span>
        </EntityLink>
      ) : (
        <EntityChip key={`${String(at)}-${ref}`} refId={ref} />
      ),
    );
    last = at + match[0].length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return <>{parts}</>;
}
