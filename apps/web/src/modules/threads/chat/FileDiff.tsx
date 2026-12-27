import { CodeDiff } from '@wrapt/ui';

/** The one file that imports `CodeDiff`, so the diff library stays in a lazy chunk (ADR-0027). */
export default function FileDiff({ patch, path }: { patch: string; path: string }) {
  return <CodeDiff patch={patch} path={path} className="rounded-none border-0" />;
}
