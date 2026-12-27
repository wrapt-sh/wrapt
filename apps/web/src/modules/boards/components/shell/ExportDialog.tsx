import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  SegmentedControl,
} from '@wrapt/ui';
import { Download } from 'lucide-react';
import { useId, useState } from 'react';
import { downloadBlob, notify } from '@/shell/sdk';
import type { BoardUi } from '../../canvas/board-ui';
import { exportBoardMarkdown } from '../../canvas/export-markdown';
import { exportBoardPdf } from '../../canvas/export-pdf';
import { exportBoardPng, exportFileName, exportSize } from '../../canvas/export-png';
import { exportBounds } from '@wrapt/board-engine';
import { useCanvasTheme } from '../../canvas/theme';

type Format = 'png' | 'pdf' | 'md';
type Scope = 'board' | 'selection';
type Scale = '1' | '2';
type PdfMode = 'frames' | 'board';

const EXTENSIONS: Record<Format, string> = { png: 'png', pdf: 'pdf', md: 'md' };

/**
 * Export the board as a PNG (the whole board or the selection, 1x or 2x, optionally transparent),
 * a PDF (raster pages by frame, or the whole board) or a Markdown outline. Images are painted by
 * the engine's painter (the same drawing as canvas mode, at full detail) in the app's current
 * theme and saved under the board's title.
 */
export function ExportDialog({
  ui,
  title,
  onClose,
}: {
  ui: BoardUi;
  title: string;
  onClose: () => void;
}) {
  const store = ui.session.store;
  const theme = useCanvasTheme();
  const selected = store.selection;
  const [format, setFormat] = useState<Format>('png');
  const [scope, setScope] = useState<Scope>(selected.length > 0 ? 'selection' : 'board');
  const [scale, setScale] = useState<Scale>('1');
  const [transparent, setTransparent] = useState(false);
  const [pdfMode, setPdfMode] = useState<PdfMode>('frames');
  const [includeAll, setIncludeAll] = useState(false);
  const transparentId = useId();
  const includeAllId = useId();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const items = store.sortedItems();
  const frames = items.filter((item) => item.t === 'frame');
  const presented = frames.filter((item) => item.pr !== null).length;
  const ids = scope === 'selection' ? selected : undefined;
  const bounds = exportBounds(items, { ids });
  const size = bounds && format === 'png' ? exportSize(bounds, Number(scale)) : null;
  const fileName = exportFileName(title, EXTENSIONS[format]);

  const make = async (): Promise<Blob> => {
    if (format === 'pdf') {
      return exportBoardPdf(items, {
        mode: pdfMode,
        includeUnpresented: includeAll,
        theme,
        title,
      });
    }
    if (format === 'md') return exportBoardMarkdown(items, { title });
    return exportBoardPng(items, { scale: Number(scale), transparent, theme, ids });
  };

  const run = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const blob = await make();
      downloadBlob(blob, fileName);
      notify({ title: `Downloaded ${fileName}` });
      onClose();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : 'The export failed.');
      setBusy(false);
    }
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Export board</DialogTitle>
          <DialogDescription>{title}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="flex flex-col gap-1.5">
            <span className="text-sm font-medium text-fg-2">Format</span>
            <SegmentedControl<Format>
              label="Format"
              options={[
                { value: 'png', label: 'PNG' },
                { value: 'pdf', label: 'PDF' },
                { value: 'md', label: 'Markdown outline' },
              ]}
              value={format}
              onValueChange={(next) => {
                setFormat(next);
                setError(null);
              }}
            />
          </div>
          {format === 'png' && (
            <>
              <div className="flex flex-col gap-1.5">
                <span className="text-sm font-medium text-fg-2">Area</span>
                <SegmentedControl<Scope>
                  label="Area"
                  options={[
                    { value: 'board', label: 'Whole board' },
                    {
                      value: 'selection',
                      label:
                        selected.length > 0
                          ? `Selection (${String(selected.length)})`
                          : 'Selection',
                      disabled: selected.length === 0,
                    },
                  ]}
                  value={scope}
                  onValueChange={setScope}
                />
              </div>
              <div className="flex flex-col gap-1.5">
                <span className="text-sm font-medium text-fg-2">Scale</span>
                <SegmentedControl<Scale>
                  label="Scale"
                  options={[
                    { value: '1', label: '1x' },
                    { value: '2', label: '2x' },
                  ]}
                  value={scale}
                  onValueChange={setScale}
                />
                {size?.capped === true && (
                  <p className="text-sm text-fg-3">
                    Reduced: the board is too large for one image at this size.
                  </p>
                )}
              </div>
              <label htmlFor={transparentId} className="flex items-center gap-2 text-md">
                <Checkbox
                  id={transparentId}
                  checked={transparent}
                  onCheckedChange={(next) => {
                    setTransparent(next);
                  }}
                  aria-label="Transparent background"
                />
                Transparent background
              </label>
            </>
          )}
          {format === 'pdf' && (
            <>
              <div className="flex flex-col gap-1.5">
                <span className="text-sm font-medium text-fg-2">Pages</span>
                <SegmentedControl<PdfMode>
                  label="Pages"
                  options={[
                    { value: 'frames', label: 'By frame' },
                    { value: 'board', label: 'Whole board' },
                  ]}
                  value={pdfMode}
                  onValueChange={setPdfMode}
                />
                <p className="text-xs text-fg-3">
                  {pdfMode === 'frames'
                    ? `${String(presented)} of ${String(frames.length)} frames are in the presentation, one page each.`
                    : 'One page with the whole board.'}
                </p>
              </div>
              {pdfMode === 'frames' && (
                <label htmlFor={includeAllId} className="flex items-center gap-2 text-md">
                  <Checkbox
                    id={includeAllId}
                    checked={includeAll}
                    onCheckedChange={(next) => {
                      setIncludeAll(next);
                    }}
                    aria-label="Include frames not in the presentation"
                  />
                  Include frames not in the presentation
                </label>
              )}
            </>
          )}
          {format === 'md' && (
            <p className="text-sm text-fg-3">
              A text outline of the frames and their notes, one heading per frame. No options.
            </p>
          )}
          {error !== null && (
            <p role="alert" className="text-sm text-bad">
              {error}
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          <span className="mr-auto self-center text-xs text-fg-3">{fileName}</span>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            disabled={busy || (format === 'png' ? bounds === undefined : items.length === 0)}
            onClick={() => void run()}
          >
            <Icon icon={Download} size={14} />
            {busy ? 'Exporting…' : 'Download'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
