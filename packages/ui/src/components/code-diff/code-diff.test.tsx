import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

interface PatchDiffMockProps {
  patch: string;
  options?: Record<string, unknown>;
  disableWorkerPool?: boolean;
}
const rendered: PatchDiffMockProps[] = [];

// The real renderer needs a browser (custom elements, workers); the stories cover it.
vi.mock('@pierre/diffs/react', () => ({
  PatchDiff: (props: PatchDiffMockProps) => {
    rendered.push(props);
    return <div data-testid="patch-diff">{props.patch}</div>;
  },
  WorkerPoolContextProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
}));
vi.mock('@pierre/diffs', () => ({ registerCustomCSSVariableTheme: vi.fn() }));

const { CodeDiff, countChangedLines } = await import('./code-diff');

const PATCH = `diff --git a/src/app.ts b/src/app.ts
index 1111111..2222222 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,4 +1,4 @@
 const a = 1;
-const b = 2;
+const b = 3;
 const c = 4;
 const d = 5;
@@ -20,3 +20,4 @@
 export {};
-old();
+next();
+extra();
`;

function bigPatch(changed: number): string {
  const lines = Array.from({ length: changed }, (_, i) => `+line ${String(i)}`);
  return `--- a/big.ts\n+++ b/big.ts\n@@ -0,0 +1,${String(changed)} @@\n${lines.join('\n')}\n`;
}

function setWide(wide: boolean) {
  window.matchMedia = (query: string) =>
    ({
      matches: wide && query.includes('1100'),
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    }) as unknown as MediaQueryList;
}

beforeEach(() => {
  rendered.length = 0;
  setWide(true);
});

describe('countChangedLines', () => {
  it('counts added and removed lines, not file headers', () => {
    expect(countChangedLines(PATCH)).toEqual({ added: 3, removed: 2 });
  });
});

describe('CodeDiff', () => {
  it('is a region named by the path, with a header button showing the counts as text', () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" />);
    const region = screen.getByRole('region', { name: 'Changes in src/app.ts' });
    const header = within(region).getByRole('button', { name: /src\/app\.ts/ });
    expect(header).toHaveAttribute('aria-expanded', 'true');
    expect(header).toHaveTextContent('+3');
    expect(header).toHaveTextContent('−2');
    expect(within(region).getByTestId('patch-diff')).toHaveTextContent('const b = 3;');
  });

  it('hands the renderer text markers, the stacked layout and a single-file header-less view', () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" />);
    const options = rendered[0]?.options;
    expect(options).toMatchObject({
      diffStyle: 'unified',
      diffIndicators: 'classic',
      disableFileHeader: true,
    });
  });

  it('collapses and expands from the header', async () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" />);
    const header = screen.getByRole('button', { name: /src\/app\.ts/ });
    await userEvent.click(header);
    expect(header).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByTestId('patch-diff')).toBeNull();
    await userEvent.click(header);
    expect(header).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByTestId('patch-diff')).toBeInTheDocument();
  });

  it('toggles between stacked and split', async () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" />);
    const stacked = screen.getByRole('button', { name: 'Stacked' });
    const split = screen.getByRole('button', { name: 'Split' });
    expect(stacked).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(split);
    expect(split).toHaveAttribute('aria-pressed', 'true');
    expect(rendered.at(-1)?.options).toMatchObject({ diffStyle: 'split' });
    await userEvent.click(stacked);
    expect(rendered.at(-1)?.options).toMatchObject({ diffStyle: 'unified' });
  });

  it('starts split when asked, on a wide viewport', () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" defaultLayout="split" />);
    expect(screen.getByRole('button', { name: 'Split' })).toHaveAttribute('aria-pressed', 'true');
    expect(rendered[0]?.options).toMatchObject({ diffStyle: 'split' });
  });

  it('stays stacked on a narrow viewport even when split is chosen', () => {
    setWide(false);
    render(<CodeDiff patch={PATCH} path="src/app.ts" defaultLayout="split" />);
    expect(rendered[0]?.options).toMatchObject({ diffStyle: 'unified' });
  });

  it('keeps a diff at the limit open and collapses one above it behind Load diff', async () => {
    const { unmount } = render(<CodeDiff patch={bigPatch(3000)} path="big.ts" />);
    expect(screen.getByTestId('patch-diff')).toBeInTheDocument();
    unmount();

    render(<CodeDiff patch={bigPatch(3001)} path="big.ts" />);
    expect(screen.queryByTestId('patch-diff')).toBeNull();
    expect(screen.getByText(/3,001 changed lines/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Load diff' }));
    expect(screen.getByTestId('patch-diff')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Load diff' })).toBeNull();
  });

  it('uses the main thread when workers are unavailable', () => {
    render(<CodeDiff patch={PATCH} path="src/app.ts" />);
    expect(rendered[0]?.disableWorkerPool).toBe(true);
  });
});
