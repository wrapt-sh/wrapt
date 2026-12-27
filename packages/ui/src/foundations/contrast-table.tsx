import { PAIRS, THEMES, evaluateContrast } from '../tokens/contrast-pairs';
import type { ThemeName } from '../tokens/parse';
import { tokensCss } from './tokens-data';

const RESULTS = evaluateContrast(tokensCss);

/** The declared contrast pairs with their ratios in one theme: the same data the CI test checks. */
export function ContrastTable({ theme }: { theme: ThemeName }) {
  if (!THEMES.includes(theme)) throw new Error(`Unknown theme ${theme}`);
  const rows = RESULTS.filter((r) => r.theme === theme);
  return (
    <table className="w-full max-w-4xl border-collapse bg-surface text-sm text-fg">
      <caption className="pb-2 text-left text-md font-medium text-fg-2">
        Declared contrast pairs, {theme} theme ({PAIRS.length} pairs)
      </caption>
      <thead>
        <tr className="border-b border-line text-left text-2xs tracking-eyebrow text-fg-2 uppercase">
          <th scope="col" className="px-2 py-1.5 font-medium">
            Foreground
          </th>
          <th scope="col" className="px-2 py-1.5 font-medium">
            Background
          </th>
          <th scope="col" className="px-2 py-1.5 font-medium">
            Sample
          </th>
          <th scope="col" className="px-2 py-1.5 font-medium">
            Kind
          </th>
          <th scope="col" className="px-2 py-1.5 text-right font-medium">
            Ratio
          </th>
          <th scope="col" className="px-2 py-1.5 text-right font-medium">
            Minimum
          </th>
          <th scope="col" className="px-2 py-1.5 font-medium">
            Result
          </th>
        </tr>
      </thead>
      <tbody>
        {rows.map((r) => (
          <tr
            key={`${r.fg}|${r.bg}|${r.kind}`}
            data-slot="contrast-row"
            data-pass={String(r.pass)}
            className="border-b border-line"
          >
            <td className="px-2 py-1 font-mono">{r.fg}</td>
            <td className="px-2 py-1 font-mono">{r.bg}</td>
            <td className="px-2 py-1">
              <span
                aria-hidden="true"
                className="flex h-5 w-14 items-center justify-center rounded-xs border border-line-2 font-medium"
                style={{ background: `var(${r.bg})`, color: `var(${r.fg})` }}
              >
                {/* Text pairs show text; UI pairs show a shape (3:1 applies to graphics, not text). */}
                {r.kind === 'text' ? (
                  'Aa'
                ) : (
                  <span className="h-2 w-8 rounded-xs" style={{ background: `var(${r.fg})` }} />
                )}
              </span>
            </td>
            <td className="px-2 py-1">{r.kind}</td>
            <td className="px-2 py-1 text-right font-mono tabular-nums">{r.ratio.toFixed(2)}</td>
            <td className="px-2 py-1 text-right font-mono tabular-nums">{r.min.toFixed(1)}</td>
            <td
              className={r.pass ? 'px-2 py-1 text-good-ink' : 'px-2 py-1 font-medium text-bad-ink'}
            >
              {r.pass ? 'Pass' : 'Fail'}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
