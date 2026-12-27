import { CORE_TOP } from '@/shell/nav.config';
import type { NavItem } from '@/shell/nav/model';

/** What the module rail draws: the core modules, then (after a separator) the others. */
export interface RailModel {
  /** Home, Threads and Loops, those of them that are present, in the model's order. */
  core: readonly NavItem[];
  /** Every other top item, in the model's order. */
  others: readonly NavItem[];
  /** Whether a separator sits between `core` and `others`: only when both are present. */
  separator: boolean;
}

/**
 * Splits the navigation model's top items for the rail (UR1). Pure and order-preserving: the
 * order itself lives in `nav.config.ts`; this only separates the core modules from the rest.
 */
export function railModel(top: readonly NavItem[]): RailModel {
  const core = top.filter((item) => CORE_TOP.includes(item.id));
  const others = top.filter((item) => !CORE_TOP.includes(item.id));
  return { core, others, separator: core.length > 0 && others.length > 0 };
}
