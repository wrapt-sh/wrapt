import type { NavProps } from '../../look/Shell';

/** How a screen leads on: the same for every screen. */
export interface ScreenNav {
  onBack?: (() => void) | undefined;
  onNext: () => void;
  dots?: NavProps['dots'];
}
