import type { ModuleIconProps } from '@wrapt/plugin-web-sdk';

/** Three tally marks and the one that crosses them. */
export const CountersIcon = ({ size = 16, className }: ModuleIconProps) => (
  <svg
    aria-hidden="true"
    className={className}
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.7}
    strokeLinecap="round"
  >
    <path d="M7 5v14M12 5v14M17 5v14M3 16 21 8" />
  </svg>
);
