import { isAllowedHref, isUuid } from '../schema/href.ts';
import { canonicalizeDoc } from './canonicalize.ts';
import { createLexer } from './marked.ts';
import { reservedFenceNode } from './reserved.ts';
import { VARIANT_OF_ALERT, str, type DocMark, type DocNode } from './types.ts';

/**
 * Wrapt Markdown to a ProseMirror JSON document (plan 4.3 "Parse").
 *
 * marked produces the tokens (its `Lexer` over the dedicated instance in `marked.ts`); this module
 * turns them into nodes. The result always goes through `canonicalizeDoc`, so it is in the
 * canonical domain by construction. Nothing here touches the DOM.
 */

interface Tok {
  type: string;
  raw?: string;
  text?: string;
  tokens?: Tok[];
  [key: string]: unknown;
}

type Lexer = ReturnType<typeof createLexer>;

interface Ctx {
  lexer: Lexer;
  inCell: boolean;
}

const EMPTY_PARAGRAPH: DocNode = { type: 'paragraph' };

const text = (value: string, marks: DocMark[]): DocNode =>
  marks.length > 0 ? { type: 'text', text: value, marks } : { type: 'text', text: value };

/** A soft line break reads as a space; the spaces around it go. */
const softBreaks = (value: string): string => value.replace(/[ \t]*\n[ \t]*/g, ' ');

/** The plain text of inline tokens (image alt text, file names): no marks, no structure. */
function plain(tokens: Tok[] | undefined): string {
  let out = '';
  for (const t of tokens ?? []) {
    switch (t.type) {
      case 'text':
      case 'escape':
      case 'codespan':
        out += t.tokens !== undefined && t.type === 'text' ? plain(t.tokens) : (t.text ?? '');
        break;
      case 'br':
        out += ' ';
        break;
      case 'entityRef':
        out += (t['label'] as string | null) ?? String(t['ref']);
        break;
      case 'mention':
        out += `@${String(t['handle'])}`;
        break;
      case 'idMarker':
        break;
      case 'cellBreak':
        out += t.raw ?? '';
        break;
      default:
        out += t.tokens === undefined ? (t.text ?? t.raw ?? '') : plain(t.tokens);
    }
  }
  return softBreaks(out);
}

const FILE_SCHEME = 'harness-file:';
const FILE_LABEL = new Set([
  'text',
  'escape',
  'strong',
  'em',
  'del',
  'codespan',
  'underline',
  'highlight',
]);

/** The UUID of a `harness-file:<uuid>` URL, or null. */
function fileId(href: string): string | null {
  if (!href.startsWith(FILE_SCHEME)) return null;
  const id = href.slice(FILE_SCHEME.length);
  return isUuid(id) ? id : null;
}

function inline(tokens: Tok[] | undefined, marks: DocMark[], ctx: Ctx): DocNode[] {
  const out: DocNode[] = [];
  const add = (...nodes: DocNode[]) => out.push(...nodes);
  for (const t of tokens ?? []) {
    switch (t.type) {
      case 'text':
        if (t.tokens !== undefined) add(...inline(t.tokens, marks, ctx));
        else add(text(softBreaks(t.text ?? ''), marks));
        break;
      case 'escape':
        add(text(t.text ?? '', marks));
        break;
      case 'codespan':
        add(text(t.text ?? '', [...marks, { type: 'code' }]));
        break;
      case 'strong':
        add(...inline(t.tokens, [...marks, { type: 'bold' }], ctx));
        break;
      case 'em':
        add(...inline(t.tokens, [...marks, { type: 'italic' }], ctx));
        break;
      case 'del':
        add(...inline(t.tokens, [...marks, { type: 'strike' }], ctx));
        break;
      case 'underline':
        add(...inline(t.tokens, [...marks, { type: 'underline' }], ctx));
        break;
      case 'highlight':
        add(...inline(t.tokens, [...marks, { type: 'highlight' }], ctx));
        break;
      case 'br':
        add({ type: 'hardBreak' });
        break;
      case 'cellBreak':
        add(ctx.inCell ? { type: 'hardBreak' } : text(t.raw ?? '', marks));
        break;
      case 'idMarker':
      case 'checkbox':
        break;
      case 'entityRef': {
        const label = t['label'] as string | null;
        const attrs: Record<string, unknown> = { ref: t['ref'] };
        if (label !== null) attrs['label'] = label;
        add({ type: 'entityRef', attrs, ...(marks.length > 0 ? { marks } : {}) });
        break;
      }
      case 'mention':
        add({
          type: 'mention',
          attrs: { handle: t['handle'] },
          ...(marks.length > 0 ? { marks } : {}),
        });
        break;
      case 'link': {
        const href = str(t['href']);
        let children = t.tokens;
        // GFM `www.` autolinks: the link text is the (absolute) href it was given
        if (t.raw === t.text && /^www\./.test(t.raw ?? '') && href.startsWith('http://'))
          children = [{ type: 'text', raw: href, text: href }];
        add(
          ...inline(
            children,
            isAllowedHref(href) ? [...marks, { type: 'link', attrs: { href } }] : marks,
            ctx,
          ),
        );
        break;
      }
      case 'image': {
        const href = str(t['href']);
        const alt = plain(t.tokens) || href;
        if (alt === '') break;
        add(text(alt, isAllowedHref(href) ? [...marks, { type: 'link', attrs: { href } }] : marks));
        break;
      }
      default:
        if (t.tokens !== undefined) add(...inline(t.tokens, marks, ctx));
        else if ((t.text ?? t.raw ?? '') !== '')
          add(text(softBreaks(t.text ?? t.raw ?? ''), marks));
    }
  }
  return out;
}

/** True when a link label holds only text, escapes, code and the marks around them. */
function isPlainLabel(tokens: Tok[] | undefined): boolean {
  return (tokens ?? []).every(
    (t) => FILE_LABEL.has(t.type) && isPlainLabel(t.type === 'text' ? undefined : t.tokens),
  );
}

/** `harnessImage` / `harnessFile` when the paragraph is just one `harness-file:` image or link. */
function fileBlock(tokens: Tok[] | undefined): DocNode | null {
  const real = (tokens ?? []).filter((t) => t.type !== 'idMarker');
  if (real.length !== 1) return null;
  const only = real[0] as Tok;
  const href = str(only['href']);
  const id = fileId(href);
  if (id === null) return null;
  if (only.type === 'image') {
    const attrs: Record<string, unknown> = { file_id: id };
    const alt = plain(only.tokens);
    const caption = only['title'];
    if (alt !== '') attrs['alt'] = alt;
    if (typeof caption === 'string' && caption !== '') attrs['caption'] = caption;
    return { type: 'harnessImage', attrs };
  }
  // a link around plain text only: a hard break, chip or mention inside keeps it a paragraph
  const plainLabel = isPlainLabel(only.tokens);
  if (only.type === 'link' && only.raw?.startsWith('[') === true && plainLabel) {
    return { type: 'harnessFile', attrs: { file_id: id, name: plain(only.tokens) } };
  }
  return null;
}

function paragraph(t: Tok, ctx: Ctx): DocNode {
  const file = fileBlock(t.tokens);
  if (file !== null) return file;
  const content = inline(t.tokens, [], ctx);
  return content.length > 0 ? { type: 'paragraph', content } : { ...EMPTY_PARAGRAPH };
}

const CHECKBOX = /^\[([ xX])\]$/;

function listItem(item: Tok, ctx: Ctx): { task: boolean; checked: boolean; content: DocNode[] } {
  let tokens = item.tokens ?? [];
  let task = item['task'] === true;
  let checked = item['checked'] === true;
  if (tokens[0]?.type === 'checkbox') {
    task = true;
    checked = tokens[0]['checked'] === true;
    tokens = tokens.slice(1);
  } else if (
    (tokens[0]?.type === 'text' || tokens[0]?.type === 'paragraph') &&
    CHECKBOX.test((tokens[0].text ?? '').trim())
  ) {
    // an empty task item: `- [ ]` (marked needs text after the box to see a task)
    const m = CHECKBOX.exec((tokens[0].text ?? '').trim()) as RegExpExecArray;
    task = true;
    checked = m[1] !== ' ';
    tokens = tokens.slice(1);
  }
  let content = blocks(tokens, ctx);
  if (content[0]?.type !== 'paragraph') content = [{ ...EMPTY_PARAGRAPH }, ...content];
  return { task, checked, content };
}

function list(t: Tok, ctx: Ctx): DocNode[] {
  const ordered = t['ordered'] === true;
  const start = typeof t['start'] === 'number' ? t['start'] : 1;
  const groups: { task: boolean; items: DocNode[] }[] = [];
  for (const raw of (t['items'] as Tok[] | undefined) ?? []) {
    const item = listItem(raw, ctx);
    const last = groups.at(-1);
    const node: DocNode = item.task
      ? {
          type: 'taskItem',
          ...(item.checked ? { attrs: { checked: true } } : {}),
          content: item.content,
        }
      : { type: 'listItem', content: item.content };
    if (last !== undefined && last.task === item.task) last.items.push(node);
    else groups.push({ task: item.task, items: [node] });
  }
  return groups.map((g, i) => {
    if (g.task) return { type: 'taskList', content: g.items };
    if (ordered)
      return {
        type: 'orderedList',
        ...(i === 0 && start !== 1 ? { attrs: { start } } : {}),
        content: g.items,
      };
    return { type: 'bulletList', content: g.items };
  });
}

const ALERT = /^\[!(NOTE|TIP|WARNING|CAUTION)\][ \t]*$/;

function blockquote(t: Tok, ctx: Ctx): DocNode {
  const children = t.tokens ?? [];
  const first = children[0];
  if (first?.type === 'paragraph') {
    const lines = (first.text ?? '').split('\n');
    const m = ALERT.exec(lines[0] as string);
    if (m !== null) {
      const rest = lines.slice(1).join('\n');
      const head: DocNode[] =
        rest.trim() === ''
          ? []
          : [
              paragraph(
                {
                  type: 'paragraph',
                  raw: rest,
                  text: rest,
                  tokens: ctx.lexer.inlineTokens(rest) as Tok[],
                },
                ctx,
              ),
            ];
      const content = [...head, ...blocks(children.slice(1), ctx)];
      const variant = VARIANT_OF_ALERT[m[1] as string] as string;
      return {
        type: 'callout',
        ...(variant === 'info' ? {} : { attrs: { variant } }),
        content,
      };
    }
  }
  return { type: 'blockquote', content: blocks(children, ctx) };
}

function table(t: Tok, ctx: Ctx): DocNode {
  type Cell = { tokens: Tok[]; align: string | null };
  const cellCtx: Ctx = { ...ctx, inCell: true };
  const row = (cells: Cell[], header: boolean): DocNode => ({
    type: 'tableRow',
    content: cells.map((cell) => {
      const content = inline(cell.tokens, [], cellCtx);
      return {
        type: header ? 'tableHeader' : 'tableCell',
        ...(cell.align === null ? {} : { attrs: { align: cell.align } }),
        content: [content.length > 0 ? { type: 'paragraph', content } : { ...EMPTY_PARAGRAPH }],
      };
    }),
  });
  const rows = [
    row(t['header'] as Cell[], true),
    ...(t['rows'] as Cell[][]).map((cells) => row(cells, false)),
  ];
  return { type: 'table', content: rows };
}

function code(t: Tok): DocNode {
  const language = str(t['lang']).trim().split(/\s+/)[0] as string;
  const body = t.text ?? '';
  const lang = language === '' ? null : language;
  const reserved = reservedFenceNode(lang, body);
  if (reserved !== null) return reserved;
  return {
    type: 'codeBlock',
    ...(lang === null ? {} : { attrs: { language: lang } }),
    ...(body === '' ? {} : { content: [{ type: 'text', text: body }] }),
  };
}

function blocks(tokens: Tok[] | undefined, ctx: Ctx): DocNode[] {
  const out: DocNode[] = [];
  for (const t of tokens ?? []) {
    switch (t.type) {
      case 'paragraph':
      case 'text':
        out.push(paragraph(t, ctx));
        break;
      case 'heading': {
        const depth = typeof t['depth'] === 'number' ? t['depth'] : 1;
        const level = Math.min(depth, 3);
        const content = inline(t.tokens, [], ctx);
        out.push({
          type: 'heading',
          ...(level === 1 ? {} : { attrs: { level } }),
          ...(content.length > 0 ? { content } : {}),
        });
        break;
      }
      case 'hr':
        out.push({ type: 'horizontalRule' });
        break;
      case 'code':
        out.push(code(t));
        break;
      case 'blockquote':
        out.push(blockquote(t, ctx));
        break;
      case 'list':
        out.push(...list(t, ctx));
        break;
      case 'table':
        out.push(table(t, ctx));
        break;
      case 'details': {
        const summary = str(t['summary']);
        out.push({
          type: 'details',
          content: [
            { type: 'detailsSummary', ...(summary === '' ? {} : { content: [text(summary, [])] }) },
            { type: 'detailsContent', content: blocks(t.tokens, ctx) },
          ],
        });
        break;
      }
      case 'html':
        out.push({ type: 'paragraph', content: [text(t.raw ?? '', [])] });
        break;
      default:
        // space, def, idMarker: nothing to show
        break;
    }
  }
  return out;
}

/** Parses Wrapt Markdown into a document in the canonical domain. */
export function parseMarkdown(markdown: string): DocNode {
  const lexer = createLexer();
  const tokens = lexer.lex(markdown) as unknown as Tok[];
  const content = blocks(tokens, { lexer, inCell: false });
  return canonicalizeDoc({
    type: 'doc',
    content: content.length > 0 ? content : [{ ...EMPTY_PARAGRAPH }],
  });
}
