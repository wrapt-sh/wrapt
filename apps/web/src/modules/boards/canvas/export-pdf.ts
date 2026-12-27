import {
  exportItems,
  framePages,
  LIGHT_THEME,
  wholeBoardPage,
  writePdf,
  type BoardItem,
  type PdfPage,
  type Rect,
  type Theme,
} from '@wrapt/board-engine';
import { projectCardItems } from './cards/card-display';
import {
  exportSize,
  loadExportImages,
  paintToCanvas,
  type ExportCanvas,
  type ExportDeps,
} from './export-png';
import { cardFaceResolver } from './find/card-face';

/** Pages are drawn at 2x (plan decision 5), lower when the page is too large for one canvas. */
const PDF_SCALE = 2;
/** World units to PDF points. */
const POINTS_PER_UNIT = 0.75;
const JPEG_QUALITY = 0.92;
const PAGE_WHITE = '#ffffff'; // color-check-ignore: Canvas 2D takes a literal colour; a PDF page is always on white

export interface ExportPdfOptions {
  /** One page per frame (presentation order), or one page with the whole board. */
  mode: 'frames' | 'board';
  /** In `frames` mode, also export the frames that are not in the presentation. */
  includeUnpresented: boolean;
  /** Ignored: pages are white, so they are always painted with the light palette. */
  theme: Theme;
  /** The board's title: the document title of the PDF. */
  title: string;
}

interface PagePlan {
  bounds: Rect;
  /** The ids the painter gets; the whole board when omitted. */
  ids?: readonly string[] | undefined;
}

function planPages(items: readonly BoardItem[], options: ExportPdfOptions): PagePlan[] {
  const whole = (): PagePlan[] => {
    const page = wholeBoardPage(items);
    return page ? [{ bounds: page.bounds }] : [];
  };
  if (options.mode === 'board') return whole();
  if (framePages(items, { onlyPresented: false }).length === 0) return whole();
  const pages = framePages(items, { onlyPresented: !options.includeUnpresented });
  if (pages.length === 0) {
    throw new Error(
      'No frame is in the presentation. Include the other frames, or export the whole board.',
    );
  }
  return pages.map((page) => ({ bounds: page.bounds, ids: page.ids }));
}

function blobBytes(blob: Blob): Promise<Uint8Array> {
  if (typeof blob.arrayBuffer === 'function') {
    return blob.arrayBuffer().then((buffer) => new Uint8Array(buffer));
  }
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      resolve(new Uint8Array(reader.result as ArrayBuffer));
    };
    reader.onerror = () => {
      reject(new Error('The browser could not read the page image.'));
    };
    reader.readAsArrayBuffer(blob);
  });
}

function jpegOf(canvas: ExportCanvas): Promise<Blob> {
  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob(
      (blob) => {
        if (blob) resolve(blob);
        else reject(new Error('The browser could not make a PDF page.'));
      },
      'image/jpeg',
      JPEG_QUALITY,
    );
  });
}

/**
 * Exports the board as a PDF of raster pages, drawn by the same painter as PNG export: one page
 * per frame in presentation order (or the whole board), on white with the light palette whatever the app's theme, as JPEG at 2x. An image that
 * does not load is the painter's placeholder; any other failure fails the export.
 */
export async function exportBoardPdf(
  items: readonly BoardItem[],
  options: ExportPdfOptions,
  deps: ExportDeps = {},
): Promise<Blob> {
  const plans = planPages(items, options);
  if (plans.length === 0) {
    throw new Error('There is nothing to export.');
  }
  const cardFace = deps.cardFace ?? cardFaceResolver;
  const images = new Map<string, unknown>();
  const pages: PdfPage[] = [];
  for (const plan of plans) {
    const chosen = projectCardItems(exportItems(items, plan.ids), cardFace);
    const size = exportSize(plan.bounds, PDF_SCALE);
    await loadExportImages(chosen, deps, images);
    const canvas = paintToCanvas(
      items,
      chosen,
      plan.bounds,
      size,
      { theme: LIGHT_THEME, transparent: false, fill: PAGE_WHITE },
      images,
      deps,
    );
    pages.push({
      width: plan.bounds.w * POINTS_PER_UNIT,
      height: plan.bounds.h * POINTS_PER_UNIT,
      jpeg: await blobBytes(await jpegOf(canvas)),
      pxWidth: size.width,
      pxHeight: size.height,
    });
  }
  const bytes = writePdf(pages, { title: options.title });
  return new Blob([bytes.slice().buffer], { type: 'application/pdf' });
}
