import { useLayoutEffect, useRef, useState } from 'react';
import { COLOR_TOKENS } from './tokens-data';

function Swatch({ token, theme }: { token: string; theme: string | undefined }) {
  const ref = useRef<HTMLSpanElement>(null);
  const [computed, setComputed] = useState('');
  // Keyed on the theme the story was given: the decorator applies it in a layout effect rendered
  // before this one, so by now the computed value is the new theme's.
  useLayoutEffect(() => {
    if (ref.current) setComputed(getComputedStyle(ref.current).backgroundColor);
  }, [token, theme]);
  return (
    <li data-slot="swatch" data-token={token} className="flex items-center gap-2.5 text-sm">
      <span
        ref={ref}
        aria-hidden="true"
        className="size-8 shrink-0 rounded-sm border border-line-2"
        style={{ background: `var(${token})` }}
      />
      <span className="flex min-w-0 flex-col">
        <span className="font-mono text-fg">{token}</span>
        <span data-slot="swatch-value" className="truncate font-mono text-xs text-fg-2">
          {computed}
        </span>
      </span>
    </li>
  );
}

/** Every colour token as a swatch with the value the browser computes in the current theme. */
export function ColorSwatches({ theme }: { theme: string | undefined }) {
  return (
    <div className="bg-surface p-3 text-fg">
      <h2 className="mb-3 text-lg font-semibold">
        Colour tokens ({COLOR_TOKENS.length}), computed in the current theme
      </h2>
      <ul className="m-0 grid list-none grid-cols-[repeat(auto-fill,minmax(230px,1fr))] gap-x-4 gap-y-2.5 p-0">
        {COLOR_TOKENS.map((token) => (
          <Swatch key={token} token={token} theme={theme} />
        ))}
      </ul>
    </div>
  );
}
