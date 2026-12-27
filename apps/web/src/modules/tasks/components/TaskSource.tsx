import type { ReactNode } from 'react';
import { EntityChip } from '@/shell/sdk';
import type { Source } from '../types';

export type RenderTaskChip = (ref: string, title?: string) => ReactNode;
export const renderTaskChip: RenderTaskChip = (ref, title) => (
  <EntityChip refId={ref} title={title} />
);

export function TaskSource({
  source,
  renderChip = renderTaskChip,
}: {
  source: Source | null | undefined;
  renderChip?: RenderTaskChip;
}) {
  const linkRow =
    'flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-md';
  if (!source) return <p className={`${linkRow} text-fg-3`}>Created manually</p>;
  return (
    <div className="space-y-2 text-sm">
      <div className={linkRow}>{renderChip(`${source.ref}${source.anchor ?? ''}`)}</div>
      {source.excerpt && (
        <blockquote className="border-l-2 border-line-2 py-0.5 pl-3 text-md leading-relaxed whitespace-pre-wrap text-fg-2">
          {source.excerpt}
        </blockquote>
      )}
    </div>
  );
}
