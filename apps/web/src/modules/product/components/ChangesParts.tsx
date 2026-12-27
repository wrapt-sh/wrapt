import type { ReactNode } from 'react';
import { PersonName } from '@/shell/sdk';
import { originText } from '../changes';
import type { Annotation } from '../types';

/** The mockup's `.tag`: 20 px, `--sunken`, an inset line, 12 px. */
export const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-[12px] whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** Who made it: "Automatic · release" or "Manual · <name>". */
export function SourceText({ annotation }: { annotation: Annotation }): ReactNode {
  return annotation.source === 'manual' ? (
    <>
      Manual · <PersonName userId={annotation.created_by} />
    </>
  ) : (
    <>Automatic · {originText(annotation.origin)}</>
  );
}
