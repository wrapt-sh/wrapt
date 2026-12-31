import type { SearchRowProps } from '@wrapt/plugin-web-sdk';
import { CountersIcon } from './Icon';

export default function SearchRow({ item }: SearchRowProps) {
  return (
    <span className="flex min-w-0 items-center gap-2">
      <CountersIcon className="text-fg-3" />
      <span className="truncate">{item.title}</span>
      <span className="ml-auto font-mono text-sm text-fg-3">{item.ref}</span>
    </span>
  );
}
