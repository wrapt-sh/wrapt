import {
  buttonVariants,
  Menu,
  MenuContent,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
  SegmentedControl,
} from '@wrapt/ui';
import { useRef } from 'react';
import { useShortcut } from '@/shell/sdk';
import { RANGES, type Dimension, type Grain, type QueryFilter } from '../types';
import { FilterButton } from './MetricFilters';

const GRAINS: { value: Grain; label: string }[] = [
  { value: 'day', label: 'Day' },
  { value: 'week', label: 'Week' },
  { value: 'month', label: 'Month' },
];

export interface MetricControlsProps {
  range: number;
  grain: Grain;
  segment: string | undefined;
  compare: boolean;
  dimensions: readonly Dimension[];
  onRange: (weeks: number) => void;
  onGrain: (grain: Grain) => void;
  onSegment: (dimension: string | undefined) => void;
  onCompare: (on: boolean) => void;
  /** The Metrics tab's filters (PA-FR-26); the Explore bar has none. */
  filterCount?: number;
  onAddFilter?: (filter: QueryFilter) => void;
}

const NONE = '__none';

/**
 * The Metrics view bar controls (PA-FR-26, an intentional difference from the mockup): range,
 * granularity, a segment and the comparison with the previous period. Each is a view option in
 * the URL; the screen turns defaults into `undefined`.
 */
export function MetricControls(props: MetricControlsProps) {
  const { dimensions, segment } = props;
  const trigger = useRef<HTMLButtonElement>(null);
  // `s` opens the segment menu (PRD-07 §6).
  useShortcut({
    id: 'product.segment',
    keys: 's',
    scope: 'route:product',
    group: 'Product analytics',
    label: 'Choose a segment',
    run: () => {
      trigger.current?.focus();
      trigger.current?.click();
    },
  });
  return (
    <div className="flex items-center gap-2">
      <SegmentedControl
        label="Range"
        value={String(props.range)}
        options={RANGES.map((r) => ({ value: String(r), label: `${String(r)}w` }))}
        onValueChange={(value) => {
          props.onRange(Number(value));
        }}
      />
      <SegmentedControl<Grain>
        label="Granularity"
        value={props.grain}
        options={GRAINS}
        onValueChange={props.onGrain}
      />
      <Menu>
        <MenuTrigger ref={trigger} className={buttonVariants({ size: 'sm' })}>
          Segment: {segment ?? 'None'}
        </MenuTrigger>
        <MenuContent>
          <MenuRadioGroup
            value={segment ?? NONE}
            onValueChange={(value: string) => {
              props.onSegment(value === NONE ? undefined : value);
            }}
          >
            <MenuRadioItem closeOnClick value={NONE}>
              None
            </MenuRadioItem>
            {dimensions.map((d) => (
              <MenuRadioItem key={d.name} closeOnClick value={d.name}>
                {d.name}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuContent>
      </Menu>
      <button
        type="button"
        aria-pressed={props.compare}
        title="Compare with the previous period"
        onClick={() => {
          props.onCompare(!props.compare);
        }}
        className={buttonVariants({ size: 'sm', variant: props.compare ? 'default' : 'ghost' })}
      >
        Compare
      </button>
      {props.onAddFilter ? (
        <FilterButton
          dimensions={dimensions}
          count={props.filterCount ?? 0}
          onAdd={props.onAddFilter}
        />
      ) : null}
    </div>
  );
}
