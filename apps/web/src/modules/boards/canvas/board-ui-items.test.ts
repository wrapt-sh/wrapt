import { normalizeCells } from '@wrapt/board-engine';
import { describe, expect, it, vi } from 'vitest';
import type { LinkPreviewResult } from '../types';
import type { BoardUiOptions, UploadPurpose } from './board-ui';
import { fakeUi, itemId, makeBoardStore, pointerAt } from './test-support';

const key = (ui: ReturnType<typeof fakeUi>, k: string): void => {
  ui.key({ type: 'down', key: k, shift: false, alt: false, meta: false });
};

const click = (ui: ReturnType<typeof fakeUi>, at: { x: number; y: number }): void => {
  ui.pointer(pointerAt('down', at));
  ui.pointer(pointerAt('up', at));
};

const LOADED: LinkPreviewResult = {
  url: 'https://docs.example/a',
  title: 'Rollout checklist',
  description: 'A short guide.',
  site: 'Example Docs',
  status: 'loaded',
};

/** A preview request that answers with `LOADED` for whatever link it is asked about. */
function loadedPreview() {
  return vi.fn((...args: [url: string]) =>
    Promise.resolve<LinkPreviewResult>({ ...LOADED, url: args[0] }),
  );
}

/** A preview request that stays open until `settle` answers it. */
function deferredPreview() {
  let resolve: (value: LinkPreviewResult) => void = () => undefined;
  const fn = vi.fn(
    () =>
      new Promise<LinkPreviewResult>((done) => {
        resolve = done;
      }),
  );
  return {
    fn,
    settle: (value: LinkPreviewResult): void => {
      resolve(value);
    },
  };
}

describe('the pen tool in the board UI (BD7a)', () => {
  it('is chosen with P and draws one stroke, one undo step', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    key(ui, 'p');
    expect(ui.state.get().tool).toBe('pen');
    ui.pointer(pointerAt('down', { x: 100, y: 100 }));
    ui.pointer(pointerAt('move', { x: 140, y: 130 }));
    expect(ui.preview.get()?.stroke?.points.length).toBeGreaterThanOrEqual(2);
    ui.pointer(pointerAt('move', { x: 200, y: 100 }));
    ui.pointer(pointerAt('up', { x: 200, y: 100 }));
    const strokes = store.sortedItems().filter((item) => item.t === 'stroke');
    expect(strokes).toHaveLength(1);
    expect(ui.preview.get()?.stroke ?? null).toBeNull();
    expect(store.undo()).toBe(true);
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('is not offered to a read-only person', () => {
    const ui = fakeUi(makeBoardStore(), {}, true);
    key(ui, 'p');
    ui.setTool('pen');
    expect(ui.state.get().tool).toBe('hand');
  });
});

describe('the placing tools: Table, Embed link and File (BD7a)', () => {
  it('puts a 3 x 3 table where the canvas is clicked and goes back to select', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.setTool('table');
    expect(ui.placing()).toBe('table');
    expect(ui.state.get().tool).toBe('table');
    click(ui, { x: 400, y: 300 });
    const table = store.sortedItems()[0];
    expect(table?.t).toBe('table');
    expect(table?.g.slice(0, 4)).toEqual([235, 243, 330, 114]);
    expect(normalizeCells(table?.d['cells'])).toHaveLength(3);
    expect(store.selection).toEqual([table?.id]);
    expect(ui.state.get().tool).toBe('select');
    expect(ui.placing()).toBeNull();
  });

  it('puts nothing for a drag, and leaves the tool on Escape or on another tool key', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.setTool('table');
    ui.pointer(pointerAt('down', { x: 100, y: 100 }));
    ui.pointer(pointerAt('move', { x: 180, y: 160 }));
    ui.pointer(pointerAt('up', { x: 180, y: 160 }));
    expect(store.sortedItems()).toHaveLength(0);
    expect(ui.placing()).toBe('table');
    key(ui, 'Escape');
    expect(ui.state.get().tool).toBe('select');
    ui.setTool('embed');
    key(ui, 'n');
    expect(ui.state.get().tool).toBe('sticky');
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('opens the link dialog for Embed link, at the click', () => {
    const ui = fakeUi(makeBoardStore());
    ui.setTool('embed');
    click(ui, { x: 400, y: 300 });
    expect(ui.embedDialog.get()).toEqual({ mode: 'new', at: { x: 400, y: 300 } });
    expect(ui.state.get().tool).toBe('select');
  });

  it('asks for a file for the File tool and puts its card at the click', async () => {
    const pdf = new File(['pdf'], 'plan.pdf', { type: 'application/pdf' });
    const upload = vi.fn((...args: [file: File, purpose: UploadPurpose]) =>
      Promise.resolve({ id: 'file-1', name: args[0].name }),
    );
    const store = makeBoardStore();
    const ui = fakeUi(store, { upload, pickFile: () => Promise.resolve(pdf) });
    ui.setTool('file');
    click(ui, { x: 400, y: 300 });
    await vi.waitFor(() => {
      expect(store.sortedItems()).toHaveLength(1);
    });
    expect(upload).toHaveBeenCalledWith(pdf, 'attachment');
    expect(store.sortedItems()[0]).toMatchObject({
      t: 'file',
      d: { file: 'file-1', name: 'plan.pdf', size: 3, mime: 'application/pdf' },
    });
    expect(store.sortedItems()[0]?.g.slice(0, 4)).toEqual([250, 264, 300, 72]);
  });

  it('puts nothing when the file picker is cancelled', async () => {
    const upload = vi.fn();
    const store = makeBoardStore();
    const ui = fakeUi(store, { upload, pickFile: () => Promise.resolve(undefined) });
    expect(await ui.chooseFile({ x: 0, y: 0 })).toBeUndefined();
    expect(upload).not.toHaveBeenCalled();
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('does not enter a placing tool when read-only', () => {
    const ui = fakeUi(makeBoardStore(), {}, true);
    ui.setTool('table');
    expect(ui.placing()).toBeNull();
    expect(ui.state.get().tool).toBe('hand');
  });
});

describe('files dropped and pasted (BD7a)', () => {
  function setup(extra: BoardUiOptions = {}) {
    const upload = vi.fn((...args: [file: File, purpose: UploadPurpose]) =>
      Promise.resolve({ id: `id-${args[0].name}`, name: args[0].name }),
    );
    const store = makeBoardStore();
    const ui = fakeUi(store, {
      upload,
      imageSize: () => Promise.resolve({ width: 200, height: 100 }),
      ...extra,
    });
    return { upload, store, ui };
  }

  it('makes a file card of a PDF with its name and size, an image of a PNG', async () => {
    const { upload, store, ui } = setup();
    const pdf = new File(['12345'], 'plan.pdf', { type: 'application/pdf' });
    const png = new File(['x'], 'shot.png', { type: 'image/png' });
    ui.addFiles([pdf, png], { x: 500, y: 300 });
    await vi.waitFor(() => {
      expect(store.sortedItems()).toHaveLength(2);
    });
    expect(upload).toHaveBeenCalledWith(pdf, 'attachment');
    expect(upload).toHaveBeenCalledWith(png, 'image');
    const byType = Object.fromEntries(store.sortedItems().map((item) => [item.t, item]));
    expect(byType['file']?.d).toMatchObject({
      file: 'id-plan.pdf',
      name: 'plan.pdf',
      size: 5,
      mime: 'application/pdf',
    });
    expect(byType['image']?.d).toMatchObject({ file: 'id-shot.png', name: 'shot.png' });
  });

  it('omits the type of a file the browser could not name', async () => {
    const { store, ui } = setup();
    await ui.addFile(new File(['x'], 'notes'), { x: 0, y: 0 });
    expect(store.sortedItems()[0]?.d).toEqual({ file: 'id-notes', name: 'notes', size: 1 });
  });

  it('tells the person when the upload fails, and adds nothing', async () => {
    const notify = vi.fn();
    const upload = vi.fn(() => Promise.reject(new Error('The upload failed (500). Try again.')));
    const store = makeBoardStore();
    const ui = fakeUi(store, { upload, notify });
    expect(await ui.addFile(new File(['x'], 'a.pdf'), { x: 0, y: 0 })).toBeUndefined();
    expect(notify).toHaveBeenCalledWith(
      'Could not add the file',
      'The upload failed (500). Try again.',
    );
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('keeps files off a read-only board', async () => {
    const upload = vi.fn();
    const store = makeBoardStore();
    const ui = fakeUi(store, { upload }, true);
    expect(await ui.addFile(new File(['x'], 'a.pdf'))).toBeUndefined();
    expect(upload).not.toHaveBeenCalled();
  });

  it('replaces the file of a card with the one picked, as an attachment', async () => {
    const next = new File(['abcdefg'], 'v2.pdf', { type: 'application/pdf' });
    const { upload, store, ui } = setup({ pickFile: () => Promise.resolve(next) });
    const id = await ui.addFile(new File(['x'], 'v1.pdf', { type: 'application/pdf' }), {
      x: 0,
      y: 0,
    });
    expect(id).toBeDefined();
    expect(await ui.replaceFile(id ?? '')).toBe(true);
    expect(upload).toHaveBeenLastCalledWith(next, 'attachment');
    expect(store.item(id ?? '')?.d).toMatchObject({ file: 'id-v2.pdf', name: 'v2.pdf', size: 7 });
  });
});

describe('embed cards and their preview (BD7a, ADR-0057)', () => {
  const at = { x: 400, y: 300 };

  it('placing an embed asks for the preview once and stores it in the item, one undo step', async () => {
    const linkPreview = loadedPreview();
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview });
    const id = ui.addEmbed('https://docs.example/a', at);
    expect(id).toBeDefined();
    expect(linkPreview).toHaveBeenCalledTimes(1);
    expect(linkPreview).toHaveBeenCalledWith('https://docs.example/a');
    await vi.waitFor(() => {
      expect(store.item(id ?? '')?.d['title']).toBe('Rollout checklist');
    });
    expect(store.item(id ?? '')?.d).toEqual({
      url: 'https://docs.example/a',
      title: 'Rollout checklist',
      description: 'A short guide.',
      site: 'Example Docs',
    });
    expect(store.item(id ?? '')?.g[3]).toBe(150);
    expect(ui.embedStatus.get().get(id ?? '')).toBeUndefined();
    // The preview and the taller card are one step; the card itself is the step before.
    expect(store.undo()).toBe(true);
    expect(store.item(id ?? '')?.d).toEqual({ url: 'https://docs.example/a' });
    expect(store.item(id ?? '')?.g[3]).toBe(74);
    expect(linkPreview).toHaveBeenCalledTimes(1);
  });

  it('a pasted link becomes an embed and asks for the preview once', async () => {
    const linkPreview = loadedPreview();
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview });
    ui.pasteText(' https://docs.example/a\n', at);
    const items = store.sortedItems();
    expect(items).toHaveLength(1);
    expect(items[0]?.t).toBe('embed');
    expect(items[0]?.d['url']).toBe('https://docs.example/a');
    expect(linkPreview).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      expect(store.item(items[0]?.id ?? '')?.d['title']).toBe('Rollout checklist');
    });
  });

  it('text that is not a link still pastes as text', () => {
    const linkPreview = vi.fn();
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview });
    ui.pasteText('see https://docs.example/a for details', at);
    expect(store.sortedItems()[0]?.t).toBe('text');
    expect(linkPreview).not.toHaveBeenCalled();
  });

  it('shows the host and says so when the preview cannot be loaded', async () => {
    const notify = vi.fn();
    const linkPreview = vi.fn(() => Promise.reject(new Error('blocked')));
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview, notify });
    const id = ui.addEmbed('https://docs.example/a', at) ?? '';
    await vi.waitFor(() => {
      expect(ui.embedStatus.get().get(id)).toBe('unavailable');
    });
    expect(notify).toHaveBeenCalledWith('Preview unavailable', 'docs.example');
    expect(store.item(id)?.d).toEqual({ url: 'https://docs.example/a' });
  });

  it('treats an unavailable answer like a failure', async () => {
    const notify = vi.fn();
    const linkPreview = vi.fn(() =>
      Promise.resolve({ url: 'https://docs.example/a', status: 'unavailable' as const }),
    );
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview, notify });
    const id = ui.addEmbed('https://docs.example/a', at) ?? '';
    await vi.waitFor(() => {
      expect(ui.embedStatus.get().get(id)).toBe('unavailable');
    });
    expect(store.item(id)?.d['title']).toBeUndefined();
  });

  it('refuses a link that is not http or https, with nothing placed or asked', () => {
    const notify = vi.fn();
    const linkPreview = vi.fn();
    const store = makeBoardStore();
    const ui = fakeUi(store, { linkPreview, notify });
    expect(ui.addEmbed('javascript:alert(1)', at)).toBeUndefined();
    expect(ui.addEmbed('file:///etc/passwd', at)).toBeUndefined();
    expect(notify).toHaveBeenCalledWith('Only http and https links can be embedded');
    expect(linkPreview).not.toHaveBeenCalled();
    expect(store.sortedItems()).toHaveLength(0);
  });

  it('Load preview on an existing card, agent-made or not, asks once per request', async () => {
    const linkPreview = loadedPreview();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, w: 300, h: 74, d: { url: 'https://docs.example/a' } },
    ]);
    const ui = fakeUi(store, { linkPreview });
    expect(linkPreview).not.toHaveBeenCalled();
    expect(await ui.loadEmbedPreview(itemId(1))).toBe(true);
    expect(linkPreview).toHaveBeenCalledTimes(1);
    expect(store.item(itemId(1))?.d['title']).toBe('Rollout checklist');
    // Refresh asks again.
    expect(await ui.loadEmbedPreview(itemId(1))).toBe(true);
    expect(linkPreview).toHaveBeenCalledTimes(2);
  });

  it('does not ask twice while a request is on its way', async () => {
    const { fn: linkPreview, settle } = deferredPreview();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, w: 300, h: 74, d: { url: 'https://docs.example/a' } },
    ]);
    const ui = fakeUi(store, { linkPreview });
    const first = ui.loadEmbedPreview(itemId(1));
    expect(ui.embedStatus.get().get(itemId(1))).toBe('loading');
    expect(await ui.loadEmbedPreview(itemId(1))).toBe(false);
    settle(LOADED);
    expect(await first).toBe(true);
    expect(linkPreview).toHaveBeenCalledTimes(1);
  });

  it('drops an answer for a link that was edited while it was on its way', async () => {
    const { fn: linkPreview, settle } = deferredPreview();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, w: 300, h: 74, d: { url: 'https://docs.example/a' } },
    ]);
    const ui = fakeUi(store, { linkPreview });
    const pending = ui.loadEmbedPreview(itemId(1));
    expect(ui.editEmbedUrl(itemId(1), 'https://other.example/b')).toBe(true);
    settle(LOADED);
    expect(await pending).toBe(false);
    expect(store.item(itemId(1))?.d).toEqual({ url: 'https://other.example/b' });
  });

  it('never asks while read-only, for a locked card or a card without a link', async () => {
    const linkPreview = loadedPreview();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://docs.example/a' }, lock: true },
      { n: 2, t: 'embed', x: 300, y: 0, d: {} },
    ]);
    const ui = fakeUi(store, { linkPreview });
    expect(await ui.loadEmbedPreview(itemId(1))).toBe(false);
    expect(await ui.loadEmbedPreview(itemId(2))).toBe(false);
    const viewer = fakeUi(store, { linkPreview }, true);
    expect(await viewer.loadEmbedPreview(itemId(1))).toBe(false);
    expect(viewer.addEmbed('https://docs.example/a')).toBeUndefined();
    expect(linkPreview).not.toHaveBeenCalled();
  });

  it('edits the link: the old preview goes, the card shrinks, nothing is asked', () => {
    const linkPreview = vi.fn();
    const store = makeBoardStore([
      {
        n: 1,
        t: 'embed',
        x: 0,
        y: 0,
        w: 300,
        h: 150,
        d: { url: 'https://docs.example/a', title: 'Old', description: 'Old text', site: 'Old' },
      },
    ]);
    const ui = fakeUi(store, { linkPreview });
    expect(ui.editEmbedUrl(itemId(1), ' https://docs.example/b ')).toBe(true);
    expect(store.item(itemId(1))?.d).toEqual({ url: 'https://docs.example/b' });
    expect(store.item(itemId(1))?.g[3]).toBe(74);
    expect(linkPreview).not.toHaveBeenCalled();
  });

  it('opens the link of an embed in a new tab, http and https only', () => {
    const openUrl = vi.fn();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://docs.example/a' } },
      { n: 2, t: 'embed', x: 300, y: 0, d: { url: 'javascript:alert(1)' } },
    ]);
    const ui = fakeUi(store, { openUrl });
    ui.openEmbedLink(itemId(1));
    ui.openEmbedLink(itemId(2));
    expect(openUrl).toHaveBeenCalledTimes(1);
    expect(openUrl).toHaveBeenCalledWith('https://docs.example/a');
  });
});

describe('the tag filter (BD7a)', () => {
  it('keeps normalised tags, shows the find bar, and clears', () => {
    const ui = fakeUi(makeBoardStore());
    expect(ui.find.get()).toBe(false);
    ui.setTagFilter([' Design ', 'design', 'ship']);
    expect(ui.tagFilter.get()).toEqual(['Design', 'ship']);
    expect(ui.find.get()).toBe(true);
    ui.toggleTagFilter('SHIP');
    expect(ui.tagFilter.get()).toEqual(['Design']);
    ui.setTagFilter([]);
    expect(ui.tagFilter.get()).toEqual([]);
  });

  it('does not publish a change that changes nothing', () => {
    const ui = fakeUi(makeBoardStore());
    ui.setTagFilter(['a']);
    const seen = vi.fn();
    ui.tagFilter.subscribe(seen);
    ui.setTagFilter(['a']);
    expect(seen).not.toHaveBeenCalled();
  });
});

describe('table structure from the item menu (BD7a)', () => {
  const table = {
    n: 1,
    t: 'table' as const,
    x: 0,
    y: 0,
    w: 300,
    h: 120,
    d: {
      cells: [
        ['a', 'b', 'c'],
        ['', '', ''],
        ['', '', ''],
      ],
    },
  };

  it('adds a row and a column, growing the table by one of them, one undo step each', () => {
    const store = makeBoardStore([table]);
    const ui = fakeUi(store);
    const id = itemId(1);
    expect(ui.changeTable(id, 'add-row')).toBe(true);
    expect(normalizeCells(store.item(id)?.d['cells'])).toHaveLength(4);
    expect(store.item(id)?.g.slice(2, 4)).toEqual([300, 160]);
    expect(ui.changeTable(id, 'add-col')).toBe(true);
    expect(normalizeCells(store.item(id)?.d['cells'])[0]).toHaveLength(4);
    expect(store.item(id)?.g.slice(2, 4)).toEqual([400, 160]);
    expect(store.undo()).toBe(true);
    expect(normalizeCells(store.item(id)?.d['cells'])[0]).toHaveLength(3);
    expect(store.item(id)?.g.slice(2, 4)).toEqual([300, 160]);
  });

  it('removes the last row and column down to one of each', () => {
    const store = makeBoardStore([table]);
    const ui = fakeUi(store);
    const id = itemId(1);
    expect(ui.changeTable(id, 'remove-row')).toBe(true);
    expect(ui.changeTable(id, 'remove-col')).toBe(true);
    expect(normalizeCells(store.item(id)?.d['cells'])).toEqual([
      ['a', 'b'],
      ['', ''],
    ]);
    expect(store.item(id)?.g.slice(2, 4)).toEqual([200, 80]);
    ui.changeTable(id, 'remove-row');
    ui.changeTable(id, 'remove-col');
    expect(ui.changeTable(id, 'remove-row')).toBe(false);
    expect(ui.changeTable(id, 'remove-col')).toBe(false);
  });

  it('stops at 20 rows, refuses a locked table and a read-only person', () => {
    const store = makeBoardStore([table, { ...table, n: 2, lock: true }]);
    const ui = fakeUi(store);
    for (let i = 0; i < 17; i += 1) expect(ui.changeTable(itemId(1), 'add-row')).toBe(true);
    expect(ui.changeTable(itemId(1), 'add-row')).toBe(false);
    expect(ui.changeTable(itemId(2), 'add-row')).toBe(false);
    expect(fakeUi(store, {}, true).changeTable(itemId(1), 'remove-row')).toBe(false);
  });
});
