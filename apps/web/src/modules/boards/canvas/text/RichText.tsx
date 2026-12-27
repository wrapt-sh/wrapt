import type { InlineNode, TextBlock } from '@wrapt/board-engine';
import type { MouseEvent, ReactNode } from 'react';

function openOnModifier(event: MouseEvent<HTMLAnchorElement>): void {
  // A plain click selects the item (the canvas handles it); Cmd or Ctrl opens the link.
  if (!event.metaKey && !event.ctrlKey) event.preventDefault();
  event.stopPropagation();
}

function inline(node: InlineNode, key: number): ReactNode {
  if (node.kind === 'ref') {
    return (
      <span key={key} data-ref={node.ref} className="rounded-sm bg-sunken px-1 text-fg-2">
        {node.label !== '' ? node.label : node.ref}
      </span>
    );
  }
  let content: ReactNode = node.text;
  const marks = node.marks;
  if (marks?.strike === true) content = <s>{content}</s>;
  if (marks?.italic === true) content = <em>{content}</em>;
  if (marks?.bold === true) content = <strong>{content}</strong>;
  if (marks?.link !== undefined) {
    content = (
      <a
        href={marks.link}
        target="_blank"
        rel="noopener noreferrer"
        title="Cmd-click to open"
        onClick={openOnModifier}
      >
        {content}
      </a>
    );
  }
  return <span key={key}>{content}</span>;
}

function line(content: readonly InlineNode[]): ReactNode {
  return content.length === 0 ? <br /> : content.map((node, index) => inline(node, index));
}

/** The text blocks as read-only markup: one `div` per paragraph, a `ul` for a bullet list. */
export function RichText({ blocks }: { blocks: readonly TextBlock[] }) {
  return (
    <>
      {blocks.map((block, index) =>
        block.kind === 'paragraph' ? (
          <div key={index}>{line(block.content)}</div>
        ) : (
          <ul key={index}>
            {block.items.map((item, at) => (
              <li key={at}>{line(item)}</li>
            ))}
          </ul>
        ),
      )}
    </>
  );
}
