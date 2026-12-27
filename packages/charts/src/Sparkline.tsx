import { Area, LinePath } from '@visx/shape';
import { runsOf, slotColor, type Slot } from './internal';

export interface SparklineProps {
  data: readonly (number | null)[];
  slot?: Slot;
  width?: number;
  height?: number;
}

/**
 * A port of the mockup's `spark`: a 1.5 px line with a 10% fill and an end dot, no axes. It is
 * `aria-hidden`; the tile that holds it carries the label and the numbers.
 */
export function Sparkline({ data, slot = 1, width = 120, height = 32 }: SparklineProps) {
  const color = slotColor(slot);
  const values = data.filter((v): v is number => v != null);
  const lo = values.length ? Math.min(...values) : 0;
  const hi = values.length ? Math.max(...values) : 1;
  const n = data.length;
  const X = (i: number) => 1 + (n <= 1 ? (width - 6) / 2 : (i * (width - 6)) / (n - 1));
  const Y = (v: number) => 3 + (height - 6) * (1 - (v - lo) / (hi - lo || 1));
  const runs = runsOf(data.map((y, i) => ({ x: i, y })));
  let endIdx = -1;
  data.forEach((v, i) => {
    if (v != null) endIdx = i;
  });
  const filled = runs.length === 1 && runs[0]?.length === data.length;
  return (
    <svg
      width={width}
      height={height}
      aria-hidden="true"
      focusable="false"
      style={{ display: 'block', overflow: 'visible' }}
    >
      {runs.map((run, i) =>
        run.length === 1 ? (
          <circle
            key={i}
            cx={X((run[0] as { x: number }).x)}
            cy={Y((run[0] as { y: number }).y)}
            r={1.5}
            style={{ fill: color }}
          />
        ) : (
          <g key={i}>
            {filled ? (
              <Area
                data={run}
                x={(d) => X(d.x)}
                y0={height}
                y1={(d) => Y(d.y)}
                style={{ fill: color, fillOpacity: 0.1, stroke: 'none' }}
              />
            ) : null}
            <LinePath
              data={run}
              x={(d) => X(d.x)}
              y={(d) => Y(d.y)}
              style={{ fill: 'none', stroke: color, strokeWidth: 1.5, strokeLinejoin: 'round' }}
            />
          </g>
        ),
      )}
      {endIdx >= 0 ? (
        <circle
          cx={X(endIdx)}
          cy={Y(data[endIdx] as number)}
          r={3}
          style={{ fill: color, stroke: 'var(--surface)', strokeWidth: 1.5 }}
        />
      ) : null}
    </svg>
  );
}
