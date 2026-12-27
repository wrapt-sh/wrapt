import { describe, expect, it } from 'vitest';
import { MAX_PDF_PAGE_POINTS, pdfTextString, writePdf } from './pdf.ts';
import type { PdfPage } from './pdf.ts';

/** Bytes as a Latin-1 string, one char per byte, so offsets in the string are offsets in the file. */
function latin1(bytes: Uint8Array): string {
  let out = '';
  for (const b of bytes) out += String.fromCharCode(b);
  return out;
}

// Not a decodable picture, but bytes that would break a text round trip: high bytes, "endstream".
const JPEG = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x80, 0x0a, 0x0d, 0xfe, 0xff, 0xd9]);

function page(extra: Partial<PdfPage> = {}): PdfPage {
  return { width: 300, height: 200, jpeg: JPEG, pxWidth: 600, pxHeight: 400, ...extra };
}

function xrefOffsets(text: string): number[] {
  const start = Number(/startxref\n(\d+)\n%%EOF$/.exec(text)?.[1]);
  expect(text.startsWith('xref\n', start)).toBe(true);
  const lines = text.slice(start).split('\n');
  const count = Number(/^0 (\d+)$/.exec(lines[1] ?? '')?.[1]);
  const offsets: number[] = [];
  for (let i = 0; i < count; i += 1) {
    const line = lines[2 + i] ?? '';
    expect(line).toMatch(/^\d{10} \d{5} [nf] $/);
    offsets.push(Number(line.slice(0, 10)));
  }
  return offsets;
}

describe('writePdf', () => {
  it('starts with the PDF 1.4 header and ends with the end marker', () => {
    const text = latin1(writePdf([page()], { title: 'Board' }));
    expect(text.startsWith('%PDF-1.4\n')).toBe(true);
    expect(text.endsWith('%%EOF')).toBe(true);
  });

  it('points every xref entry at its object', () => {
    const text = latin1(writePdf([page(), page({ width: 50, height: 60 })], { title: 'Board' }));
    const offsets = xrefOffsets(text);
    expect(offsets).toHaveLength(1 + 3 + 2 * 3);
    expect(offsets[0]).toBe(0);
    offsets.slice(1).forEach((at, index) => {
      expect(text.startsWith(`${index + 1} 0 obj\n`, at)).toBe(true);
    });
    expect(text).toContain(`/Size ${offsets.length}`);
  });

  it('counts the pages in the page tree and lists them as kids', () => {
    const text = latin1(writePdf([page(), page(), page()], { title: 'Board' }));
    expect(text).toContain('/Count 3');
    expect(text).toContain('/Kids [4 0 R 7 0 R 10 0 R]');
    expect(text.match(/\/Type \/Page /g)).toHaveLength(3);
  });

  it('writes page boxes in points and draws the image over the whole page', () => {
    const text = latin1(writePdf([page({ width: 300.5, height: 200 })], { title: 'T' }));
    expect(text).toContain('/MediaBox [0 0 300.5 200]');
    expect(text).toContain('q 300.5 0 0 200 0 0 cm /Im0 Do Q');
  });

  it('keeps the exact JPEG bytes and an exact /Length for each image stream', () => {
    const second = new Uint8Array([0xff, 0xd8, 1, 2, 3, 0xff, 0xd9]);
    const bytes = writePdf([page(), page({ jpeg: second, pxWidth: 10, pxHeight: 7 })], {
      title: 'Board',
    });
    const text = latin1(bytes);
    const streams = [...text.matchAll(/\/Filter \/DCTDecode \/Length (\d+) >>\nstream\n/g)];
    expect(streams).toHaveLength(2);
    const expected = [JPEG, second];
    streams.forEach((match, index) => {
      const length = Number(match[1]);
      const from = match.index + match[0].length;
      const jpeg = expected[index];
      expect(length).toBe(jpeg?.length);
      expect(Array.from(bytes.slice(from, from + length))).toEqual(Array.from(jpeg ?? []));
      expect(text.startsWith('\nendstream', from + length)).toBe(true);
    });
    expect(text).toContain('/Width 10 /Height 7 /ColorSpace /DeviceRGB /BitsPerComponent 8');
  });

  it('writes a content stream whose /Length matches its bytes', () => {
    const text = latin1(writePdf([page()], { title: 'Board' }));
    const match = /<< \/Length (\d+) >>\nstream\n([\s\S]*?)\nendstream/.exec(text);
    expect(match).not.toBeNull();
    expect(match?.[2]?.length).toBe(Number(match?.[1]));
  });

  it('caps a page at 14400 points a side and keeps the proportions', () => {
    const text = latin1(writePdf([page({ width: 28800, height: 7200 })], { title: 'Board' }));
    expect(MAX_PDF_PAGE_POINTS).toBe(14400);
    expect(text).toContain('/MediaBox [0 0 14400 3600]');
    const tall = latin1(writePdf([page({ width: 100, height: 43200 })], { title: 'Board' }));
    expect(tall).toContain('/MediaBox [0 0 33.333 14400]');
  });

  it('throws for zero pages', () => {
    expect(() => writePdf([], { title: 'Board' })).toThrow();
  });

  it('escapes the title', () => {
    expect(pdfTextString('Plan (v2) \\ draft')).toBe('(Plan \\(v2\\) \\\\ draft)');
    const text = latin1(writePdf([page()], { title: 'Roadmap (Q1)' }));
    expect(text).toContain('/Title (Roadmap \\(Q1\\))');
  });

  it('writes a non-ASCII title as UTF-16BE hex with a byte order mark', () => {
    expect(pdfTextString('Café')).toBe('<FEFF00430061006600E9>');
    // An astral character is a surrogate pair.
    expect(pdfTextString('a😀')).toBe('<FEFF0061D83DDE00>');
    const text = latin1(writePdf([page()], { title: 'Доска' }));
    expect(text).toContain('/Title <FEFF0414043E0441043A0430>');
  });
});
