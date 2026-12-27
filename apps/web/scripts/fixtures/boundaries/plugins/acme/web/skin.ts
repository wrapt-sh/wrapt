import '@wrapt/ui';
import { notesSkinPoint, type NotesSkin } from '@/shell/sdk';
import { helper } from './helper';

/** A plugin consuming the `notes.skin` contract from the SDK, its own files and packages only. */
export const skin: { point: typeof notesSkinPoint; impl: NotesSkin } = {
  point: notesSkinPoint,
  impl: { label: String(helper) },
};
