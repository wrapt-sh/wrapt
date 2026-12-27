/** Only the mdast fields this plugin reads or emits; no tree-walking dependency. */
interface MarkdownNode {
  type: string;
  value?: string;
  children?: MarkdownNode[];
  position?: { start: { offset?: number }; end: { offset?: number } };
  data?: { hName: string; hProperties: Record<string, string> };
}

const SKIP = new Set([
  'inlineCode',
  'code',
  'link',
  'linkReference',
  'image',
  'imageReference',
  'definition',
  'html',
]);
const word = (char: string): boolean => /[\p{Alphabetic}\p{N}_@./+%-]/u.test(char);

function token(name: string, properties: Record<string, string>, literal: string): MarkdownNode {
  return {
    type: name,
    data: { hName: name, hProperties: properties },
    children: [{ type: 'text', value: literal }],
  };
}

/**
 * Remark has already unescaped text. Keep the offsets of escaped punctuation so `\@maya`
 * remains literal. Character references are not source-level mention/ref syntax either.
 */
function sourceOffsets(raw: string, value: string): Map<number, number> {
  const offsets = new Map<number, number>();
  let decoded = 0;
  for (let i = 0; i < raw.length && decoded < value.length; i++) {
    const char = raw[i];
    if (char === '\\' && /[!-/:-@[-`{-~]/.test(raw[i + 1] ?? '')) {
      i++;
      decoded++;
    } else if (char === '&') {
      const entity = /^&(?:#\d+|#x[\da-f]+|[a-z][\da-z]+);/i.exec(raw.slice(i));
      if (entity) {
        // Find the next source character in decoded text. Even entities decoding to `@`
        // or `[` get no source offset and therefore cannot introduce tokens.
        const next = i + entity[0].length;
        const following = raw[next];
        const end = following === undefined ? value.length : value.indexOf(following, decoded + 1);
        if (end >= 0) {
          decoded = end;
          i = next - 1;
          continue;
        }
      }
      offsets.set(decoded++, i);
    } else {
      offsets.set(decoded++, i);
    }
  }
  return offsets;
}

function split(node: MarkdownNode, source: string, urls: [number, number][]): MarkdownNode[] {
  const value = node.value ?? '';
  const start = node.position?.start.offset ?? 0;
  const raw = source.slice(start, node.position?.end.offset);
  // Only start URL ranges in eligible text, never in code/HTML. They may extend across
  // GFM's email link nodes: `mailto:maya@wrapt.example?cc=@jo` is one server URL.
  for (const match of raw.matchAll(/(?:https?:\/\/|ftp:\/\/|mailto:|www\.)/gi)) {
    const at = start + match.index;
    const before = source.slice(Math.max(0, at - 2), at).match(/.$/u)?.[0] ?? '';
    if (word(before)) continue;
    const length = source.slice(at).search(/[\s<>]/);
    urls.push([at, length < 0 ? source.length : at + length]);
  }
  const offsets = sourceOffsets(raw, value);
  const out: MarkdownNode[] = [];
  let plain = 0;
  for (let i = 0; i < value.length; i++) {
    const offset = offsets.get(i);
    if (
      offset === undefined ||
      urls.some(([from, to]) => start + offset >= from && start + offset < to)
    )
      continue;
    const before = value.slice(Math.max(0, i - 2), i).match(/.$/u)?.[0] ?? '';
    let replacement: MarkdownNode | undefined;
    let end = i;
    if (value.startsWith('[[', i)) {
      const close = value.indexOf(']]', i + 2);
      if (close >= 0) {
        const content = value.slice(i + 2, close);
        const pipe = content.indexOf('|');
        const ref = (pipe < 0 ? content : content.slice(0, pipe)).trim();
        if (ref) {
          end = close + 2;
          replacement = token(
            'wrapt-ref',
            { ref, ...(pipe < 0 ? {} : { label: content.slice(pipe + 1) }) },
            value.slice(i, end),
          );
        }
      }
    } else if (value[i] === '@' && !word(before)) {
      const run = /^[A-Za-z0-9._-]*/.exec(value.slice(i + 1))?.[0] ?? '';
      const handle = run.replace(/[.\-_]+$/, '');
      const after = value.codePointAt(i + 1 + run.length);
      const followedByWord =
        after === 64 ||
        (after !== undefined &&
          after > 127 &&
          /[\p{Alphabetic}\p{N}]/u.test(String.fromCodePoint(after)));
      if (/^[A-Za-z0-9]/.test(handle) && handle.length <= 39 && !followedByWord) {
        end = i + 1 + handle.length;
        replacement = token('wrapt-mention', { handle }, value.slice(i, end));
      }
    }
    if (!replacement) continue;
    if (plain < i) out.push({ type: 'text', value: value.slice(plain, i) });
    out.push(replacement);
    plain = end;
    i = end - 1;
  }
  if (plain < value.length) out.push({ type: 'text', value: value.slice(plain) });
  return out;
}

/** Run after remark-gfm, so autolinked URLs and addresses are already skipped link nodes. */
export function remarkWraptTokens() {
  return (tree: MarkdownNode, file: { value: unknown }): void => {
    const source = String(file.value);
    const urls: [number, number][] = [];
    function walk(node: MarkdownNode): void {
      if (SKIP.has(node.type) || !node.children) return;
      node.children = node.children.flatMap((child) => {
        if (child.type === 'text') return split(child, source, urls);
        walk(child);
        return [child];
      });
    }
    walk(tree);
  };
}
