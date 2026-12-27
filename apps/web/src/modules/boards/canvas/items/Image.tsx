import { useState } from 'react';
import { stringData } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';

/** `/api/v1/files/{id}/content`: a 302 to a short-lived URL; images load only through it. */
export const boardFileUrl = (id: string): string => `/api/v1/files/${id}/content`;

/**
 * An image item: the uploaded file stretched to the item's box, with its caption (the item's text)
 * under it. A file that does not load (deleted, no access) shows a placeholder with the name.
 */
export function Image(view: ItemViewProps) {
  const { item } = view;
  const file = stringData(item, 'file');
  const name = stringData(item, 'alt') || stringData(item, 'name') || item.text || 'Image';
  const [failed, setFailed] = useState<string | null>(null);
  const broken = file === '' || failed === file;
  return (
    <ItemBox view={view} type="image" label={`Image: ${name}`} className="rounded-md">
      {broken ? (
        <div
          data-slot="image-broken"
          className="grid size-full place-items-center rounded-md border border-line-2 bg-sunken px-2 text-center text-[12.5px] text-fg-3"
        >
          {name === 'Image' ? 'Image unavailable' : `${name} (unavailable)`}
        </div>
      ) : (
        <img
          src={boardFileUrl(file)}
          alt={name}
          draggable={false}
          className="size-full rounded-md object-fill"
          onError={() => {
            setFailed(file);
          }}
        />
      )}
      {item.text !== '' && (
        <div
          data-slot="image-caption"
          className="bi-cap absolute top-full right-0 left-0 mt-1.5 text-center text-[12.5px] text-fg-2"
        >
          {item.text}
        </div>
      )}
    </ItemBox>
  );
}
