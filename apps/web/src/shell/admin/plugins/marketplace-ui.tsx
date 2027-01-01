import { cn } from '@wrapt/ui';
import { Info, type LucideIcon } from 'lucide-react';
import type { ReactNode } from 'react';
import { formatDateTime } from '@/shell/settings/format';
import { checkProblemCopy, type MarketplaceErrorMessage } from './marketplace-errors';
import { trustKind, TRUST_COPY, UNAVAILABLE_COPY, type TrustKind } from './marketplace-model';
import type { MarketplaceView } from './marketplaces-api';

/** The mockup's `.tag`: a small sunken label. */
export const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-sm text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

const CHIP: Record<TrustKind, string> = {
  official: 'bg-accent-soft text-accent-ink',
  signed: 'bg-[color-mix(in_oklab,var(--good)_8%,var(--surface))] text-good-ink',
  unsigned: 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] text-warn-ink',
  local: 'bg-sunken text-fg-2',
};

/** The mockup's `.tag.mkt-trust`: Official, Signed, Unsigned or Local, with the reason as tooltip. */
export function TrustChip({
  marketplace,
}: {
  marketplace: Pick<MarketplaceView, 'trust' | 'local'>;
}) {
  const kind = trustKind(marketplace);
  const [label, why] = TRUST_COPY[kind];
  return (
    <span title={why} className={cn(TAG, 'text-xs font-medium', CHIP[kind])}>
      {label}
    </span>
  );
}

/** A step with its `code` fragments in mono. */
export function Step({ text }: { text: string }) {
  const parts = text.split('`').map((part, index) => ({
    id: `${String(index)}:${part}`,
    part,
    code: index % 2 === 1,
  }));
  return (
    <li>
      {parts.map((p) =>
        p.code ? (
          <span key={p.id} className="font-mono">
            {p.part}
          </span>
        ) : (
          <span key={p.id}>{p.part}</span>
        ),
      )}
    </li>
  );
}

/** The mockup's `.eyebrow`. */
export function Eyebrow({ children }: { children: ReactNode }) {
  return (
    <span className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">{children}</span>
  );
}

/** The mockup's `.dsec`: an eyebrow over its content. */
export function Dsec({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <Eyebrow>{title}</Eyebrow>
      {children}
    </section>
  );
}

/** The mockup's `.conn-note`, with the same warn tint. */
export function Note({
  tone,
  alert = false,
  icon: Glyph = Info,
  children,
}: {
  tone?: 'warn';
  alert?: boolean;
  icon?: LucideIcon;
  children: ReactNode;
}) {
  return (
    <div
      {...(alert ? { role: 'alert' } : {})}
      className={cn(
        'flex items-start gap-2 rounded-[7px] px-3 py-[9px] text-md',
        tone === 'warn' ? 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]' : 'bg-sunken',
      )}
    >
      <Glyph
        aria-hidden="true"
        className={cn('mt-px size-3.5 flex-none', tone === 'warn' ? 'text-warn-ink' : 'text-fg-3')}
      />
      <span className="min-w-0 flex-1">{children}</span>
    </div>
  );
}

/** Why the official marketplace cannot be used, and what that means for the reader. */
export function UnavailableNote({ why }: { why: NonNullable<MarketplaceView['unavailable']> }) {
  const [title, detail] = UNAVAILABLE_COPY[why];
  return (
    <Note>
      <b>{title}</b>
      <br />
      {detail}
    </Note>
  );
}

/** What the last check of a marketplace found, when its list is missing or may be old. */
export function CheckNote({ marketplace }: { marketplace: MarketplaceView }) {
  const problem = marketplace.last_check?.problem;
  const from = marketplace.refreshed_at;
  if (problem) {
    const { title, detail } = checkProblemCopy(problem);
    return (
      <Note tone="warn">
        <b>{title}</b>
        <br />
        {detail}
        <br />
        <span className="text-fg-2">
          Last check {formatDateTime(marketplace.last_check?.at ?? null)}.
          {from ? ` The list below is from ${formatDateTime(from)}.` : ''}
        </span>
      </Note>
    );
  }
  return from ? null : (
    <Note>This marketplace was not read yet. Choose Refresh to read its list.</Note>
  );
}

/** The mockup's `mktWarn`: the refusal's copy with its code small beside it. */
export function RefusalNote({ error }: { error: MarketplaceErrorMessage }) {
  return (
    <Note tone="warn" alert>
      <b>{error.uncertain ? 'We could not confirm the result.' : error.title}</b>
      <br />
      {error.uncertain ? `${error.detail} The list is being refreshed.` : error.detail}
      {error.code !== null && <span className="font-mono text-2xs text-fg-3"> {error.code}</span>}
    </Note>
  );
}

/** The mockup's `.check`: a native checkbox beside its sentence. */
export function CheckRow({
  checked,
  onChange,
  disabled = false,
  children,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <label className="flex items-center gap-2 py-[3px] text-base">
      <input
        type="checkbox"
        checked={checked}
        disabled={disabled}
        className="m-0 size-[15px] accent-accent"
        onChange={(event) => {
          onChange(event.target.checked);
        }}
      />
      {children}
    </label>
  );
}

/** The signing keys of a marketplace or a preview, one fingerprint per row. */
export function KeyList({
  fingerprints,
  old = false,
}: {
  fingerprints: readonly string[];
  old?: boolean;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      {fingerprints.map((fingerprint, i) => (
        <div
          key={fingerprint}
          className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-md"
        >
          <span className="min-w-0 flex-1">
            {!old && <span className="text-2xs text-fg-3">Signing key {i + 1}</span>}
            {!old && <br />}
            <span className={cn('font-mono text-sm break-words', old && 'text-fg-3')}>
              {fingerprint}
            </span>
          </span>
        </div>
      ))}
    </div>
  );
}
