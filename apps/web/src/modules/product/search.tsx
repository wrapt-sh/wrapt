import type { SearchRowProps } from '@/shell/sdk';

/** A metric in the palette and on /search: its name and key. */
export default function MetricSearchRow({ item }: SearchRowProps) {
  return (
    <>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">{item.title}</span>
        {item.subtitle !== undefined && item.subtitle !== '' && (
          <span className="truncate text-sm text-fg-2">{item.subtitle}</span>
        )}
      </span>
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
