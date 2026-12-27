import { Button, Icon } from '@wrapt/ui';
import { Copy } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { fingerprintGroups } from './pairing-format';

/** A machine's key fingerprint in groups of four (mockup `.rnp-fp`), large enough to compare by eye. */
export function Fingerprint({ value }: { value: string }) {
  return (
    <span className="font-mono text-[15px] leading-[1.6] tracking-[0.02em] [overflow-wrap:anywhere]">
      {fingerprintGroups(value)}
    </span>
  );
}

/** The mockup's `.kv`: a label column and a value column. */
export function Facts({ rows }: { rows: [label: string, value: ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[120px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.25 text-sm">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-fg-2">{label}</dt>
          <dd className="min-w-0 break-words">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** A name that reads as a command or an address. */
export const Code = ({ children }: { children: ReactNode }) => (
  <span className="font-mono">{children}</span>
);

/** The mockup's `.codeblock` with its Copy button: a block to paste somewhere else. */
export function CopyBlock({ label, text }: { label: string; text: string }) {
  const [copied, setCopied] = useState<'yes' | 'no' | null>(null);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied('yes');
    } catch {
      setCopied('no');
    }
  };
  return (
    <div className="flex flex-col gap-1">
      <span className="text-2xs font-medium tracking-[0.06em] text-fg-3 uppercase">{label}</span>
      <pre className="m-0 rounded-[7px] border border-line bg-bg px-3 py-2.5 font-mono text-[11.5px] leading-[1.55] [overflow-wrap:anywhere] whitespace-pre-wrap text-fg select-all">
        {text}
      </pre>
      <div className="flex items-center gap-2">
        <span role="status" className="flex-1 text-sm text-fg-2">
          {copied === 'yes' && 'Copied.'}
          {copied === 'no' && 'Copying is not available here. Select the text and copy it.'}
        </span>
        <Button
          type="button"
          size="sm"
          aria-label={`Copy ${label.toLowerCase()}`}
          onClick={() => {
            void copy();
          }}
        >
          <Icon icon={Copy} size={14} />
          Copy
        </Button>
      </div>
    </div>
  );
}
