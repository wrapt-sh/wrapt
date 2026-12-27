import { PickerList, type PickerOption } from '@wrapt/ui';
import { useMemo } from 'react';
import type { Stage } from '../../types';
import { StageGlyph } from '../StageGlyph';
import type { PickerBaseProps } from './picker-types';

export interface StagePickerProps extends PickerBaseProps {
  stages: readonly Pick<Stage, 'key' | 'name' | 'kind'>[];
  /** The deal's current stage key. */
  current: string | undefined;
  onPick: (stageKey: string) => void;
}

/**
 * The pipeline's stages in order, each with its glyph; the first nine take a digit key. A pick
 * is reported, never applied: the host moves the deal.
 */
export function StagePicker({
  stages,
  current,
  onPick,
  focusOnOpen,
  onBack,
  onEscape,
}: StagePickerProps) {
  const options = useMemo<PickerOption[]>(
    () =>
      stages.map((stage, index) => ({
        value: stage.key,
        label: stage.name,
        icon: (
          <span aria-hidden="true" className="inline-flex">
            <StageGlyph stage={stage.key} kind={stage.kind} name={stage.name} />
          </span>
        ),
        ...(index < 9 ? { hint: String(index + 1) } : {}),
      })),
    [stages],
  );
  return (
    <PickerList
      label="Change stage to…"
      options={options}
      selected={current === undefined ? [] : [current]}
      numbered
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={onPick}
    />
  );
}
