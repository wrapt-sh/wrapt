import { memo } from 'react';
import {
  CONNECTOR_HIT_WIDTH,
  CONNECTOR_SELECTED,
  labelBox,
  type ConnectorModel,
} from './connector-ui';

/**
 * One connector (mockup `.bd-conns` and `.bc`): its own SVG, placed in the item layer at the
 * connector's rank, so it stacks with the items by DOM order exactly as the canvas painter orders
 * them (ADR-0100 decision 1). Each connector is its own SVG on purpose: one shared layer would put
 * every line under or over every item, never between them.
 *
 * The SVG is a zero-size box at the world origin with visible overflow, so the route is drawn in
 * world coordinates. The svg takes no pointer events itself; the wide transparent line (`bc-hit`)
 * and the label chip take them, so a click on the line reaches the canvas as it would on an item
 * and nothing above the connector in the stack is covered.
 */
export const ConnectorView = memo(
  function ConnectorView({
    model,
    selected,
    editing,
  }: {
    model: ConnectorModel;
    selected: boolean;
    /** Whether the label is being edited (the editor in the overlay replaces the chip). */
    editing: boolean;
  }) {
    const stroke = selected ? CONNECTOR_SELECTED : model.stroke;
    const width = selected ? Math.max(model.width, 3) : model.width;
    const box = labelBox(model.label);
    const name = model.label === '' ? 'Connector' : `Connector: ${model.label}`;
    return (
      <svg
        data-slot="connector"
        width={1}
        height={1}
        className="bd-conns pointer-events-none absolute top-0 left-0 z-[2] overflow-visible"
      >
        <g
          role="group"
          aria-label={name}
          data-bi={model.id}
          data-type="connector"
          data-selected={selected ? 'true' : undefined}
          className={selected ? 'bc sel' : 'bc'}
          style={{ cursor: 'pointer' }}
        >
          <path
            className="bc-hit"
            d={model.d}
            fill="none"
            stroke="transparent"
            strokeWidth={CONNECTOR_HIT_WIDTH}
            style={{ pointerEvents: 'stroke' }}
          />
          <path
            className="bc-line"
            d={model.d}
            fill="none"
            stroke={stroke}
            strokeWidth={width}
            {...(model.dash === undefined ? {} : { strokeDasharray: model.dash })}
          />
          {model.heads.map((head) => (
            <path
              key={head.end}
              className="bc-head"
              d={head.d}
              {...(head.filled
                ? { fill: stroke, stroke: 'none' }
                : {
                    fill: 'none',
                    stroke,
                    strokeWidth: width,
                    strokeLinecap: 'round' as const,
                    strokeLinejoin: 'round' as const,
                  })}
            />
          ))}
          {model.label !== '' && !editing && (
            <g
              data-slot="connector-label"
              transform={`translate(${String(model.labelAt.x)} ${String(model.labelAt.y)})`}
              style={{ pointerEvents: 'all' }}
            >
              <rect
                className="bc-lb"
                x={-box.width / 2}
                y={-box.height / 2}
                width={box.width}
                height={box.height}
                rx={5}
                style={{ fill: 'var(--surface)', stroke: 'var(--line-2)' }}
              />
              <text
                className="bc-lt"
                textAnchor="middle"
                dy={4}
                style={{ fill: 'var(--fg-2)', font: '500 12px var(--font)' }}
              >
                {model.label}
              </text>
            </g>
          )}
        </g>
      </svg>
    );
  },
  (a, b) => a.selected === b.selected && a.editing === b.editing && a.model.key === b.model.key,
);
