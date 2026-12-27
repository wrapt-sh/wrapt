import { Markdown } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { formatRef, parseRef } from '@wrapt/api-client/refs';
import { MentionChip } from '@/shell/people/MentionChip';
import { EntityChip } from '@/shell/entity/EntityChip';

/** The canonical spelling of a ref, so `t-205` and `T-205` compare equal. */
function canonical(ref: string): string | undefined {
  const parsed = parseRef(ref);
  return parsed.ok ? formatRef(parsed.value) : undefined;
}

/**
 * The Markdown renderer with the shell's chips. This is the one shell file that imports the
 * parser (react-markdown and remark, ~48 KB gzip); `MarkdownText` loads it with `React.lazy`, so
 * the parser is not in the chunk of a screen that shows no Markdown (PF-19).
 *
 * With `refs`, only those refs become chips and any other `[[X]]` is its plain text (an Ask
 * answer cites only refs its sources hold, ADR-0129 decision 7); `chip` draws them its own way
 * (Ask's mockup chips).
 */
export default function MarkdownView({
  markdown,
  refs,
  chip,
}: {
  markdown: string;
  refs?: readonly string[] | undefined;
  /** Draws an allowed ref; the shell's `EntityChip` by default. */
  chip?: ((ref: string, label: string | undefined) => ReactNode) | undefined;
}) {
  const allowed = refs ? new Set(refs.flatMap((r) => canonical(r) ?? [])) : undefined;
  return (
    <Markdown
      markdown={markdown}
      renderRef={(ref, label) => {
        const known = canonical(ref);
        if (known === undefined || (allowed !== undefined && !allowed.has(known)))
          return <>{label ?? ref}</>;
        return chip ? chip(ref, label) : <EntityChip refId={ref} title={label} />;
      }}
      renderMention={(handle) => <MentionChip handle={handle} />}
    />
  );
}
