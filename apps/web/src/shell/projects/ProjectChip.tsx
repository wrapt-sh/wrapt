import { cn } from '@wrapt/ui';

/** The five project colours of the mockup (`PRJ_COLORS`), as design tokens. */
const DOT_TOKENS = ['var(--accent)', 'var(--s3)', 'var(--s2)', 'var(--s5)', 'var(--s4)'] as const;

/** A stable index of a slug into the five colours (FNV-1a), so a project keeps its colour. */
export function projectColorIndex(slug: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < slug.length; i++) {
    hash ^= slug.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash % DOT_TOKENS.length;
}

export function projectColor(slug: string): string {
  return DOT_TOKENS[projectColorIndex(slug)] ?? DOT_TOKENS[0];
}

/** The project's colour square (`mockup` `.prj-dot`). Decorative. */
export function ProjectDot({
  slug,
  small = false,
  className,
}: {
  slug: string;
  small?: boolean;
  className?: string;
}) {
  return (
    <i
      aria-hidden="true"
      data-project-dot={slug}
      className={cn(
        'inline-block flex-none',
        small ? 'size-1.5 rounded-[2px]' : 'size-2 rounded-[3px]',
        className,
      )}
      style={{ background: projectColor(slug) }}
    />
  );
}

/** The project chip (`mockup` `.prj-chip`): the colour dot and the name, never an id. */
export function ProjectChip({ slug, name }: { slug: string; name: string }) {
  return (
    <span
      title={`Project ${name}`}
      className="prj-chip mr-1.5 inline-flex h-[18px] items-center gap-[5px] rounded-full bg-sunken px-[7px] align-[1px] text-[11px] font-medium whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--color-line)]"
    >
      <ProjectDot slug={slug} small />
      {name}
    </span>
  );
}
