/*
 * A small PDF 1.4 writer for board export (plan decision 5): one raster page per entry, each page
 * a JPEG image drawn over the whole page. No fonts and no text layer. The file is assembled from
 * byte arrays; the JPEG bytes never pass through a string.
 */

export interface PdfPage {
  /** Page size in points. */
  width: number;
  height: number;
  /** The page picture: a baseline or progressive JPEG in RGB. */
  jpeg: Uint8Array;
  pxWidth: number;
  pxHeight: number;
}

export interface PdfInfo {
  title: string;
}

/** The longest page side the format allows in practice (200 inches). */
export const MAX_PDF_PAGE_POINTS = 14400;

const MIN_PDF_PAGE_POINTS = 1;

const encoder = new TextEncoder();

function ascii(text: string): Uint8Array {
  return encoder.encode(text);
}

function concat(parts: readonly Uint8Array[]): Uint8Array {
  let length = 0;
  for (const part of parts) length += part.length;
  const out = new Uint8Array(length);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

function num(value: number): string {
  const rounded = Math.round(value * 1000) / 1000;
  return String(rounded);
}

function isPlainAscii(text: string): boolean {
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code < 0x20 || code > 0x7e) return false;
  }
  return true;
}

/** A PDF text string: ASCII literal with escapes, otherwise UTF-16BE hex with a byte order mark. */
export function pdfTextString(text: string): string {
  if (isPlainAscii(text)) {
    let out = '(';
    for (const ch of text) {
      out += ch === '(' || ch === ')' || ch === '\\' ? `\\${ch}` : ch;
    }
    return `${out})`;
  }
  let hex = 'FEFF';
  for (let i = 0; i < text.length; i += 1) {
    hex += text.charCodeAt(i).toString(16).toUpperCase().padStart(4, '0');
  }
  return `<${hex}>`;
}

function pageSize(page: PdfPage): { width: number; height: number } {
  let width = Number.isFinite(page.width) && page.width > 0 ? page.width : MIN_PDF_PAGE_POINTS;
  let height = Number.isFinite(page.height) && page.height > 0 ? page.height : MIN_PDF_PAGE_POINTS;
  const longest = Math.max(width, height);
  if (longest > MAX_PDF_PAGE_POINTS) {
    const k = MAX_PDF_PAGE_POINTS / longest;
    width *= k;
    height *= k;
  }
  return {
    width: Math.max(MIN_PDF_PAGE_POINTS, width),
    height: Math.max(MIN_PDF_PAGE_POINTS, height),
  };
}

/** Writes a PDF 1.4 document with one full-page JPEG per page. Throws for zero pages. */
export function writePdf(pages: readonly PdfPage[], info: PdfInfo): Uint8Array {
  if (pages.length === 0) throw new Error('A PDF needs at least one page');
  // Objects: 1 catalog, 2 page tree, 3 info; then page, content and image per page.
  const bodies: Uint8Array[] = [];
  const kids: string[] = [];
  pages.forEach((page, index) => {
    const base = 4 + index * 3;
    const { width, height } = pageSize(page);
    const w = num(width);
    const h = num(height);
    kids.push(`${base} 0 R`);
    bodies.push(
      ascii(
        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${w} ${h}] ` +
          `/Resources << /ProcSet [/PDF /ImageC] /XObject << /Im0 ${base + 2} 0 R >> >> ` +
          `/Contents ${base + 1} 0 R >>`,
      ),
    );
    const content = ascii(`q ${w} 0 0 ${h} 0 0 cm /Im0 Do Q`);
    bodies.push(
      concat([ascii(`<< /Length ${content.length} >>\nstream\n`), content, ascii('\nendstream')]),
    );
    bodies.push(
      concat([
        ascii(
          `<< /Type /XObject /Subtype /Image /Width ${Math.max(1, Math.round(page.pxWidth))} ` +
            `/Height ${Math.max(1, Math.round(page.pxHeight))} /ColorSpace /DeviceRGB ` +
            `/BitsPerComponent 8 /Filter /DCTDecode /Length ${page.jpeg.length} >>\nstream\n`,
        ),
        page.jpeg,
        ascii('\nendstream'),
      ]),
    );
  });
  const all: Uint8Array[] = [
    ascii('<< /Type /Catalog /Pages 2 0 R >>'),
    ascii(`<< /Type /Pages /Kids [${kids.join(' ')}] /Count ${pages.length} >>`),
    ascii(`<< /Title ${pdfTextString(info.title)} /Producer (Wrapt Boards) >>`),
    ...bodies,
  ];

  // The header's second line is binary comment bytes, which tells tools the file is binary.
  const header = concat([
    ascii('%PDF-1.4\n'),
    new Uint8Array([0x25, 0xe2, 0xe3, 0xcf, 0xd3, 0x0a]),
  ]);
  const parts: Uint8Array[] = [header];
  let offset = header.length;
  const offsets: number[] = [];
  all.forEach((body, index) => {
    offsets.push(offset);
    const chunk = concat([ascii(`${index + 1} 0 obj\n`), body, ascii('\nendobj\n')]);
    parts.push(chunk);
    offset += chunk.length;
  });
  let xref = `xref\n0 ${all.length + 1}\n0000000000 65535 f \n`;
  for (const at of offsets) xref += `${String(at).padStart(10, '0')} 00000 n \n`;
  xref +=
    `trailer\n<< /Size ${all.length + 1} /Root 1 0 R /Info 3 0 R >>\n` +
    `startxref\n${offset}\n%%EOF`;
  parts.push(ascii(xref));
  return concat(parts);
}
