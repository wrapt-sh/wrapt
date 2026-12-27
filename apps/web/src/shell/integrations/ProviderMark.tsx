import { Logo } from '@wrapt/ui';
import { providerMark } from './format';

/** The mockup's `.prov-mark`: short text on the provider's colour, an image, or the product glyph. */
const TONES: Record<string, string> = {
  github: 'bg-provider-github text-on-glyph',
  github_user: 'bg-provider-github text-on-glyph',
  granola: 'bg-provider-granola text-on-glyph',
  google: 'bg-provider-google text-on-glyph text-[14px]',
};

export function ProviderMark({
  id,
  name,
  mark,
  logo,
}: {
  id: string;
  name: string;
  mark?: string | null | undefined;
  logo?: string | null | undefined;
}) {
  const glyph = providerMark({ name, mark, logo });
  const base =
    'grid size-8 flex-none place-items-center rounded-md font-mono text-[11px] font-semibold';
  if (glyph.kind === 'app' || glyph.kind === 'image') {
    return (
      <span
        aria-hidden="true"
        className={`${base} overflow-hidden bg-surface shadow-[inset_0_0_0_1px_var(--line)]`}
      >
        {glyph.kind === 'app' ? (
          <Logo size={20} />
        ) : (
          <img src={glyph.src} alt="" className="size-5 object-contain" />
        )}
      </span>
    );
  }
  return (
    <span aria-hidden="true" className={`${base} ${TONES[id] ?? 'bg-primary text-on-primary'}`}>
      {glyph.text}
    </span>
  );
}
