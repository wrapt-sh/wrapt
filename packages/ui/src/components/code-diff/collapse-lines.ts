/**
 * Diffs with more changed lines than this wait behind a "Load diff" button (ADR-0027). Not in
 * `code-diff.tsx`, so that the number does not bring the diff library along.
 */
export const CODE_DIFF_COLLAPSE_LINES = 3000;
