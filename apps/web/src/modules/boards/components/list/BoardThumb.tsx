import { useMemo } from 'react';
import { fitPreview, THUMB_H as H, THUMB_W as W } from '../../thumb-model';
import type { TemplatePreview } from '../../types';

/** The mockup's `.bd-thumb`: 16:10, the dotted board background. */
const FRAME =
  'grid aspect-[16/10] place-items-center border-b border-line bg-sunken bg-[radial-gradient(circle,var(--line-2)_1px,transparent_1.4px)] bg-size-[14px_14px]';

/**
 * A client thumbnail: the rendered file when the server has one, else the shapes of a template
 * preview, "Blank" for an empty board (`preview === null`), the bare dots for anything else.
 */
export function BoardThumb({
  preview,
  fileId,
}: {
  preview?: TemplatePreview | null | undefined;
  fileId?: string | null | undefined;
}) {
  const cells = useMemo(() => (preview ? fitPreview(preview) : []), [preview]);
  if (fileId !== undefined && fileId !== null) {
    return (
      <div data-slot="board-thumb" className={FRAME}>
        <img
          src={`/api/v1/files/${fileId}/content`}
          alt=""
          loading="lazy"
          className="size-full object-cover"
        />
      </div>
    );
  }
  return (
    <div data-slot="board-thumb" className={FRAME}>
      {preview === null && (
        <svg viewBox={`0 0 ${String(W)} ${String(H)}`} className="size-full" aria-hidden="true">
          <text x="80" y="55" textAnchor="middle" className="fill-fg-3 text-xs font-medium">
            Blank
          </text>
        </svg>
      )}
      {preview && (
        <svg viewBox={`0 0 ${String(W)} ${String(H)}`} className="size-full" aria-hidden="true">
          {cells.map((c) =>
            c.frame ? (
              <rect
                key={c.key}
                x={c.x}
                y={c.y}
                width={c.w}
                height={c.h}
                rx={2}
                strokeWidth={0.8}
                className="fill-sunken stroke-line-2"
              />
            ) : (
              <rect
                key={c.key}
                x={c.x}
                y={c.y}
                width={c.w}
                height={c.h}
                rx={1.5}
                {...(c.fill === undefined ? {} : { style: { fill: c.fill } })}
                className="fill-line-2"
              />
            ),
          )}
        </svg>
      )}
    </div>
  );
}
