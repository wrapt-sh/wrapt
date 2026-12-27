/** The text formats the board keeps (bold, italic, strike, links and bullet lists). */
export type TextFormat = 'bold' | 'italic' | 'strike' | 'list' | 'link' | 'unlink';

type MarkFormat = 'bold' | 'italic' | 'strike' | 'link';

interface Marker {
  /** The element a new mark is written as. */
  make: string;
  /** Every element that reads as the mark (`domToBlocks` knows the same ones). */
  tags: readonly string[];
}

const MARKERS: Readonly<Record<MarkFormat, Marker>> = {
  bold: { make: 'strong', tags: ['B', 'STRONG'] },
  italic: { make: 'em', tags: ['I', 'EM'] },
  strike: { make: 's', tags: ['S', 'STRIKE', 'DEL'] },
  link: { make: 'a', tags: ['A'] },
};

const EDITOR = '[data-bd-editor]';

function editorOf(range: Range): HTMLElement | null {
  const node = range.commonAncestorContainer;
  const element = node instanceof Element ? node : node.parentElement;
  return element?.closest<HTMLElement>(EDITOR) ?? null;
}

/**
 * The text nodes the range covers, each cut at the range's ends so that every returned node is
 * wholly inside it. Reference chips are not text and stay out.
 */
function selectedTexts(range: Range, editor: HTMLElement): Text[] {
  const { startContainer, startOffset, endContainer, endOffset } = range;
  const walker = document.createTreeWalker(editor, NodeFilter.SHOW_TEXT);
  const found: Text[] = [];
  for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
    if (!(node instanceof Text) || node.length === 0) continue;
    if (node.parentElement?.closest('[data-ref]')) continue;
    if (range.intersectsNode(node)) found.push(node);
  }
  const covered: Text[] = [];
  for (const node of found) {
    const from = node === startContainer ? startOffset : 0;
    const to = node === endContainer ? endOffset : node.length;
    if (from >= to) continue;
    let target = node;
    if (to < node.length) node.splitText(to);
    if (from > 0) target = node.splitText(from);
    covered.push(target);
  }
  return covered;
}

/** The nearest element above the node (inside the editor) that carries the mark. */
function markerAbove(node: Node, marker: Marker, editor: HTMLElement): HTMLElement | null {
  for (let at = node.parentElement; at !== null && at !== editor; at = at.parentElement) {
    if (marker.tags.includes(at.tagName)) return at;
  }
  return null;
}

/** Takes the mark off one text node, splitting the marking element around it. */
function unmark(target: Text, marker: Marker, editor: HTMLElement): void {
  for (
    let at = markerAbove(target, marker, editor);
    at !== null;
    at = markerAbove(target, marker, editor)
  ) {
    const before = document.createRange();
    before.setStart(at, 0);
    before.setEndBefore(target);
    const head = before.extractContents();
    const after = document.createRange();
    after.setStartAfter(target);
    after.setEnd(at, at.childNodes.length);
    const tail = after.extractContents();
    if (head.textContent !== '') {
      const copy = at.cloneNode(false);
      copy.appendChild(head);
      at.before(copy);
    }
    if (tail.textContent !== '') {
      const copy = at.cloneNode(false);
      copy.appendChild(tail);
      at.after(copy);
    }
    at.replaceWith(...Array.from(at.childNodes));
  }
}

function wrapIn(target: Text, tag: string, href?: string): void {
  const element = document.createElement(tag);
  if (href !== undefined) {
    element.setAttribute('href', href);
    element.setAttribute('rel', 'noopener noreferrer');
    element.setAttribute('target', '_blank');
  }
  target.replaceWith(element);
  element.append(target);
}

function reselect(selection: Selection, first: Text, last: Text): void {
  const next = document.createRange();
  next.setStartBefore(first);
  next.setEndAfter(last);
  selection.removeAllRanges();
  selection.addRange(next);
}

/** Bold, italic and strike toggle over the selection; a link replaces any link under it. */
function applyMark(
  selection: Selection,
  range: Range,
  editor: HTMLElement,
  format: MarkFormat | 'unlink',
  href?: string,
): boolean {
  if (range.collapsed) {
    if (format !== 'unlink') return false;
    // Without a selection, "remove link" takes the link under the caret off whole.
    const anchor = markerAbove(range.startContainer, MARKERS.link, editor);
    if (anchor === null) return false;
    anchor.replaceWith(...Array.from(anchor.childNodes));
    return true;
  }
  const targets = selectedTexts(range, editor);
  const first = targets.at(0);
  const last = targets.at(-1);
  if (first === undefined || last === undefined) return false;
  if (format === 'unlink') {
    for (const target of targets) unmark(target, MARKERS.link, editor);
  } else if (format === 'link') {
    if (href === undefined) return false;
    for (const target of targets) {
      unmark(target, MARKERS.link, editor);
      wrapIn(target, MARKERS.link.make, href);
    }
  } else {
    const marker = MARKERS[format];
    const all = targets.every((target) => markerAbove(target, marker, editor) !== null);
    for (const target of targets) {
      if (all) unmark(target, marker, editor);
      else if (markerAbove(target, marker, editor) === null) wrapIn(target, marker.make);
    }
  }
  reselect(selection, first, last);
  return true;
}

const TOP_BLOCKS = new Set(['DIV', 'P', 'UL', 'OL']);
const isList = (element: Element): boolean => element.tagName === 'UL' || element.tagName === 'OL';

function emptyLine(tag: 'div' | 'li'): HTMLElement {
  const line = document.createElement(tag);
  line.append(document.createElement('br'));
  return line;
}

/** Makes the lines under the selection a bullet list, or plain lines when they all are one. */
function toggleList(selection: Selection, range: Range, editor: HTMLElement): boolean {
  const { startContainer, startOffset, endContainer, endOffset } = range;
  if (editor.childNodes.length === 0) editor.append(emptyLine('div'));
  const touched = new Set<Node>();
  for (const child of Array.from(editor.childNodes)) {
    if (range.intersectsNode(child) || editor.childNodes.length === 1) touched.add(child);
  }
  // Text and inline marks that sit straight in the editor become one line first.
  const lines: Element[] = [];
  let run: ChildNode[] = [];
  const flush = (): void => {
    const [firstNode] = run;
    if (firstNode === undefined) return;
    const line = document.createElement('div');
    firstNode.before(line);
    line.append(...run);
    if (run.some((node) => touched.has(node))) lines.push(line);
    run = [];
  };
  for (const child of Array.from(editor.childNodes)) {
    if (child instanceof Element && TOP_BLOCKS.has(child.tagName)) {
      flush();
      if (touched.has(child)) lines.push(child);
    } else {
      run.push(child);
    }
  }
  flush();
  if (lines.length === 0) return false;

  if (lines.every(isList)) {
    for (const list of lines) {
      const plain = Array.from(list.children).map((item) => {
        const line = document.createElement('div');
        line.append(...Array.from(item.childNodes));
        if (!line.hasChildNodes()) line.append(document.createElement('br'));
        return line;
      });
      list.replaceWith(...plain);
    }
  } else {
    for (const line of lines) {
      if (isList(line)) continue;
      const item = document.createElement('li');
      item.append(...Array.from(line.childNodes));
      if (!item.hasChildNodes()) item.append(document.createElement('br'));
      const list = document.createElement('ul');
      list.append(item);
      line.replaceWith(list);
    }
    // Lists that now touch are one list.
    for (const list of Array.from(editor.children)) {
      const before = list.previousElementSibling;
      if (list.tagName === 'UL' && before?.tagName === 'UL') {
        before.append(...Array.from(list.childNodes));
        list.remove();
      }
    }
  }

  // Moving a node resets a live range, so the selection is set again from what it was.
  if (startContainer.isConnected && endContainer.isConnected && editor.contains(startContainer)) {
    selection.setBaseAndExtent(startContainer, startOffset, endContainer, endOffset);
  } else {
    const caret = document.createRange();
    caret.selectNodeContents(editor);
    caret.collapse(false);
    selection.removeAllRanges();
    selection.addRange(caret);
  }
  return true;
}

/**
 * Applies a format to the selection of the text being edited, by changing the editor's DOM
 * directly (`document.execCommand` is deprecated): marks wrap the selected text in `strong`, `em`,
 * `s` or `a` (and a second use takes them off), a list turns the selected lines into one bullet
 * list or back into plain lines. It fires `input`, which the editor reads back into the item's
 * fragment. False where there is nothing to apply it to: no selection in an editor, or a mark with
 * no text selected.
 */
export function execFormat(format: TextFormat, value?: string): boolean {
  const selection = window.getSelection();
  if (!selection || selection.rangeCount === 0) return false;
  const range = selection.getRangeAt(0);
  const editor = editorOf(range);
  if (editor === null) return false;
  const done =
    format === 'list'
      ? toggleList(selection, range, editor)
      : applyMark(selection, range, editor, format, value);
  if (done) editor.dispatchEvent(new Event('input', { bubbles: true }));
  return done;
}
