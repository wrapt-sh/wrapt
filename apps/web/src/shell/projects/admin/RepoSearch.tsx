import { Input } from '@wrapt/ui';
import { Search } from 'lucide-react';

/** The mockup's `.search-field` of the repository lists (`obProjectBody`, `prjRepos`). */
export function RepoSearch({
  value,
  onChange,
}: {
  value: string;
  onChange: (next: string) => void;
}) {
  return (
    <div className="relative">
      <Search
        aria-hidden="true"
        className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-3"
      />
      <Input
        aria-label="Search repositories"
        placeholder="Search repositories"
        autoComplete="off"
        className="pl-8"
        value={value}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
    </div>
  );
}
