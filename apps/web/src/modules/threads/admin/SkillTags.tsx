import type { BuiltInOrigin, SkillSummary } from '@wrapt/api-client/platform';
import { Icon, Pill } from '@wrapt/ui';
import { Lock } from 'lucide-react';

/** The mockup's `srcTag`: a lock tag for a built-in skill, an accent tag for a library one. */
export function SourceTag({ source }: { source: SkillSummary['source'] }) {
  return source === 'built_in' ? (
    <Pill className="h-5 text-[11.5px]">
      <Icon icon={Lock} size={12} />
      built-in
    </Pill>
  ) : (
    <Pill variant="accent" className="h-5 text-[11.5px]">
      library
    </Pill>
  );
}

/** Who ships a built-in skill, in words. */
export const ORIGIN_LABEL: Record<BuiltInOrigin, string> = {
  harness: 'Wrapt plugin',
};
