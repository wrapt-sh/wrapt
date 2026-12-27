import {
  EntityChip,
  EntityLink,
  formatRef,
  parseRef,
  parseTextRef,
  refUrl,
  useCommand,
  usePeek,
  useShortcut,
  useShortcutScope,
} from '@/shell/sdk';
import type { EntityChipProps, SearchItem, ShortcutBinding } from '@/shell/sdk';

export const v = [
  EntityChip,
  EntityLink,
  formatRef,
  parseRef,
  parseTextRef,
  refUrl,
  useCommand,
  usePeek,
  useShortcut,
  useShortcutScope,
];
export type T = [EntityChipProps, SearchItem, ShortcutBinding];
