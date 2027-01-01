import { RecordingContext } from '@wrapt/board-engine/testing';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockBoards } from '@/mocks/boards';
import { boardItemId } from '@/mocks/boards-items';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const board = (key: string) => {
  const found = mockBoards.boards.get(key);
  if (!found) throw new Error(`no board ${key}`);
  return found;
};

afterEach(() => {
  vi.restoreAllMocks();
  Reflect.deleteProperty(URL, 'createObjectURL');
  Reflect.deleteProperty(URL, 'revokeObjectURL');
});

async function openMenu(key: string, user = 0) {
  const view = await open(`/boards/${key}`, { user });
  // The first board of the file also loads the page's code, which takes longer on a busy computer.
  await screen.findByText('Releases were calm', undefined, { timeout: 5000 });
  await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
  return view;
}

describe('the board menu (BD3 T7)', () => {
  it('offers export, duplicate, archive and delete to the owner', async () => {
    await openMenu('B-7');
    expect(await screen.findByRole('menuitem', { name: 'Export…' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Duplicate board' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Archive board' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Delete board…' })).toBeVisible();
  });

  it('keeps archive and delete for the owner', async () => {
    await openMenu('B-7', 1);
    expect(await screen.findByRole('menuitem', { name: 'Export…' })).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Duplicate board' })).toBeVisible();
    expect(screen.queryByRole('menuitem', { name: 'Archive board' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Delete board…' })).toBeNull();
  });

  it('duplicates the board and opens the copy', async () => {
    const { router } = await openMenu('B-7');
    const before = mockBoards.boards.size;
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Duplicate board' }));
    await waitFor(() => {
      expect(mockBoards.boards.size).toBe(before + 1);
    });
    await waitFor(() => {
      expect(router.state.location.pathname).not.toBe('/boards/B-7');
    });
    expect(router.state.location.pathname).toMatch(/^\/boards\/B-\d+$/);
  });

  it('archives the board and goes back to the list', async () => {
    const { router } = await openMenu('B-7');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Archive board' }));
    await waitFor(() => {
      expect(board('B-7').archivedAt).not.toBeNull();
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards');
    });
  });

  it('asks before moving the board to the trash', async () => {
    const { router } = await openMenu('B-7');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete board…' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/Delete “Sprint 41 retro”\?/)).toBeVisible();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(board('B-7').deletedAt).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete board…' }));
    await userEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Move to trash' }),
    );
    await waitFor(() => {
      expect(board('B-7').deletedAt).not.toBeNull();
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards');
    });
  });
});

describe('PNG export from the board (BD3 T7)', () => {
  function stubBrowser() {
    const ctx = new RecordingContext();
    // The minimap's canvas is in the page and also wants a context (with `setTransform`); the
    // export's canvas is detached. Each gets its own recorder so the export's calls stay clean.
    const pageCtx = Object.assign(new RecordingContext(), { setTransform: () => undefined });
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (
      this: HTMLCanvasElement,
    ) {
      // The minimap's offscreen layer (176 x 116 at ratio 1) belongs with the page recorder too.
      const minimap = this.isConnected || (this.width === 176 && this.height === 116);
      return (minimap ? pageCtx : ctx) as unknown as CanvasRenderingContext2D;
    } as never);
    vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation((done) => {
      done(new Blob(['png'], { type: 'image/png' }));
    });
    const made: Blob[] = [];
    Object.defineProperty(URL, 'createObjectURL', {
      configurable: true,
      value: (blob: Blob) => {
        made.push(blob);
        return 'blob:export';
      },
    });
    Object.defineProperty(URL, 'revokeObjectURL', { configurable: true, value: () => undefined });
    const downloads: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download);
    });
    return { ctx, made, downloads };
  }

  it('exports the whole board named after its title', async () => {
    const browser = stubBrowser();
    await openMenu('B-7');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Export…' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: 'Whole board' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(dialog).getByRole('button', { name: 'Selection' })).toBeDisabled();
    expect(within(dialog).getByText(/Sprint 41 retro\.png/)).toBeVisible();
    await userEvent.click(within(dialog).getByRole('button', { name: '2x' }));
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Transparent background' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    await waitFor(() => {
      expect(browser.downloads).toEqual(['Sprint 41 retro.png']);
    });
    expect(browser.made).toHaveLength(1);
    expect(browser.ctx.named('scale')[0]?.args).toEqual([2, 2]);
    // Transparent: no background fill of the whole image.
    expect(browser.ctx.named('fillRect')).toHaveLength(0);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Export board' })).toBeNull();
    });
  });

  it('exports the selection when there is one', async () => {
    const browser = stubBrowser();
    await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    const canvas = screen.getByRole('application', { name: 'Board canvas' });
    // A click on the first sticky (world 40,100 to 220,260 at 100%).
    const at = { clientX: 100, clientY: 150, button: 0, pointerId: 1 };
    fireEvent.pointerDown(canvas, at);
    fireEvent.pointerUp(canvas, at);
    await waitFor(() => {
      expect(document.querySelector('[data-selected="true"]')).not.toBeNull();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Export…' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: /Selection \(1\)/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    await waitFor(() => {
      expect(browser.downloads).toHaveLength(1);
    });
    const texts = browser.ctx.texts().join(' ');
    expect(texts).toContain('Releases');
    expect(texts).not.toContain('Pairing');
  });

  it('says so when the browser cannot draw', async () => {
    await openMenu('B-7');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Export…' }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(/cannot draw/i);
    expect(within(dialog).getByRole('button', { name: 'Download' })).toBeEnabled();
  });
});

describe('export formats from the dialog (BD7b C2)', () => {
  function stubDownloads() {
    const ctx = new RecordingContext();
    const pageCtx = Object.assign(new RecordingContext(), { setTransform: () => undefined });
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (
      this: HTMLCanvasElement,
    ) {
      // The minimap's offscreen layer (176 x 116 at ratio 1) belongs with the page recorder too.
      const minimap = this.isConnected || (this.width === 176 && this.height === 116);
      return (minimap ? pageCtx : ctx) as unknown as CanvasRenderingContext2D;
    } as never);
    const types: (string | undefined)[] = [];
    vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation((done, type) => {
      types.push(type);
      done(new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xd9])], { type: type ?? '' }));
    });
    const blobs: Blob[] = [];
    Object.defineProperty(URL, 'createObjectURL', {
      configurable: true,
      value: (blob: Blob) => {
        blobs.push(blob);
        return 'blob:export';
      },
    });
    Object.defineProperty(URL, 'revokeObjectURL', { configurable: true, value: () => undefined });
    const downloads: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download);
    });
    return { types, blobs, downloads };
  }

  async function openDialog() {
    await openMenu('B-7');
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Export…' }));
    return screen.findByRole('dialog', { name: 'Export board' });
  }

  it('starts on PNG and shows the options of each format', async () => {
    const dialog = await openDialog();
    expect(within(dialog).getByRole('button', { name: 'PNG' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(dialog).getByRole('button', { name: '2x' })).toBeVisible();
    expect(within(dialog).getByRole('checkbox', { name: 'Transparent background' })).toBeVisible();

    await userEvent.click(within(dialog).getByRole('button', { name: 'PDF' }));
    expect(within(dialog).getByRole('button', { name: 'By frame' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(
      within(dialog).getByText(/frames are in the presentation, one page each\./),
    ).toBeVisible();
    expect(
      within(dialog).getByRole('checkbox', { name: 'Include frames not in the presentation' }),
    ).toBeVisible();
    expect(within(dialog).queryByRole('button', { name: '2x' })).toBeNull();
    expect(within(dialog).getByText('Sprint 41 retro.pdf')).toBeVisible();

    await userEvent.click(within(dialog).getByRole('button', { name: 'Whole board' }));
    expect(within(dialog).getByText('One page with the whole board.')).toBeVisible();
    expect(
      within(dialog).queryByRole('checkbox', { name: 'Include frames not in the presentation' }),
    ).toBeNull();

    await userEvent.click(within(dialog).getByRole('button', { name: 'Markdown outline' }));
    expect(within(dialog).getByText(/No options\./)).toBeVisible();
    expect(within(dialog).queryByRole('checkbox')).toBeNull();
    expect(within(dialog).getByText('Sprint 41 retro.md')).toBeVisible();
  });

  it('downloads a PDF named after the board', async () => {
    const browser = stubDownloads();
    const dialog = await openDialog();
    await userEvent.click(within(dialog).getByRole('button', { name: 'PDF' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Whole board' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    await waitFor(() => {
      expect(browser.downloads).toEqual(['Sprint 41 retro.pdf']);
    });
    expect(browser.types).toEqual(['image/jpeg']);
    expect(browser.blobs[0]?.type).toBe('application/pdf');
    expect(await browser.blobs[0]?.text()).toMatch(/^%PDF/);
  });

  it('downloads a Markdown outline named after the board', async () => {
    const browser = stubDownloads();
    const dialog = await openDialog();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Markdown outline' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    await waitFor(() => {
      expect(browser.downloads).toEqual(['Sprint 41 retro.md']);
    });
    expect(await browser.blobs[0]?.text()).toMatch(/^# Sprint 41 retro\n/);
  });

  it('shows the error of a failed PDF export and keeps the dialog', async () => {
    const dialog = await openDialog();
    await userEvent.click(within(dialog).getByRole('button', { name: 'PDF' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Whole board' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Download' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(/cannot draw/i);
    expect(within(dialog).getByRole('button', { name: 'Download' })).toBeEnabled();
  });
});

describe('links to boards and items (BD3 T7)', () => {
  it('opens a board on the item of an item link', async () => {
    await open(`/boards/B-7#${boardItemId(3)}`);
    await screen.findByText('Pairing helped onboarding');
    const item = document.querySelector(`[data-bi="${boardItemId(3)}"]`);
    await waitFor(() => {
      expect(item).toHaveAttribute('data-selected', 'true');
    });
  });

  it('opens a board whose link names an item that is gone, without selecting anything', async () => {
    await open('/boards/B-7#bd0000009999');
    await screen.findByText('Releases were calm');
    expect(document.querySelector('[data-selected="true"]')).toBeNull();
  });

  it('peeks at a board from another screen: title, owner, edited, items', async () => {
    await open('/boards?peek=B-7');
    const drawer = await screen.findByRole('dialog');
    expect((await within(drawer).findAllByText('Sprint 41 retro')).length).toBeGreaterThan(0);
    expect(await within(drawer).findByText('Maya Lind')).toBeVisible();
    expect(within(drawer).getByText('27 items')).toBeVisible();
    expect(within(drawer).getByRole('link', { name: /Open full page/ })).toHaveAttribute(
      'href',
      '/boards/B-7',
    );
  });

  it('resolves /r/B-7 to the board', async () => {
    const { router } = await open('/r/B-7');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/boards/B-7');
    });
  });
});
