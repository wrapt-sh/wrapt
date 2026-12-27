import { boardOutline, type BoardItem, type CardFaceResolver } from '@wrapt/board-engine';
import { cardFaceResolver } from './find/card-face';

export interface ExportMarkdownOptions {
  title: string;
  /** What a Wrapt card may show; default: the resolver the board installed. */
  cardFace?: CardFaceResolver | undefined;
}

/**
 * The board as a Markdown outline file. A card the viewer may not read is "Unavailable card",
 * never its stored title (the engine's rule, through the same resolver as PNG export).
 */
export function exportBoardMarkdown(
  items: readonly BoardItem[],
  options: ExportMarkdownOptions,
): Blob {
  const cardFace = options.cardFace ?? cardFaceResolver;
  const text = boardOutline(items, { title: options.title, cardFace });
  return new Blob([text], { type: 'text/markdown;charset=utf-8' });
}
