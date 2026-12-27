# Golden fixtures

These files are the contract of Wrapt Markdown (ADR-0033, ADR-0027). The TypeScript implementation
in `src/markdown/` and the Rust converter `wrapt-doc-format` (WK2) both run every case below and
must give the same results. Prettier ignores this directory on purpose: never format these files.

## Layout

```
fixtures/markdown/<case>/
  canonical.md    required  the canonical Markdown of the document
  expected.json   required  the document, as ProseMirror JSON, in the canonical domain (below)
  input.md        optional  a non-canonical Markdown that reads as the same document
  input.json      optional  a document outside the canonical domain that canonicalizes to it
```

A directory that lacks `canonical.md` or `expected.json`, or whose `expected.json` is not a valid
`harness-doc` v1 document in the canonical domain, fails the test run. Block ids are never in a
fixture (`expected.json` has no `id` attribute).

Case names say what they cover: `node-*` and `mark-*` (every node, mark and attribute of the schema),
`nest-*` (containers inside containers), `code-*` and `chip-*` (code and `[[ref|label]]` edge cases),
`adr-0027-shared-set`, `fb-*` (one case per fallback row of plan 4.3, with an `input.md` or
`input.json`) and `jf-*` (JSON first: unmarked text that looks like syntax must come back as the same
unmarked text).

## The assertions

Each case asserts, comparing documents modulo the attributes Markdown does not carry (block `id`,
`harnessImage.width`, `harnessFile.size`, `colwidth`):

1. `parse(input ?? canonical) = expected`
2. `serialize(expected) = canonical`
3. `parse(canonical) = expected`

and, when the case has an `input.json`:

4. `canonicalize(input.json) = expected`
5. `serialize(input.json) = canonical`

`serialize` is `canonicalize` followed by the canonical emitter, so `serialize(doc) = serialize(canonicalize(doc))`
for every document. Parsing never touches a DOM: the result is the same in Node and in a browser.

## The canonical domain (plan D14)

Markdown cannot express every schema-valid document. `canonicalize` maps any valid document into the
set it can express, idempotently; the parser's output is always in that set, and for a document in it
`parse(serialize(doc)) = doc`. For any valid document `parse(serialize(doc)) = canonicalize(doc)`.

Attributes that equal their default (or are null) are omitted from the JSON, so a document has one
JSON form: `heading` without `level` is level 1, `orderedList` without `start` starts at 1, `callout`
without `variant` is `info`, `taskItem` without `checked` is unchecked, `tableCell` without `align`
has none. `text` nodes carry `marks` sorted in schema rank order (`link`, `bold`, `italic`,
`underline`, `strike`, `highlight`, `code`), and adjacent text nodes with the same marks are one node.

`canonicalize` applies, in this order of meaning (steps 1 to 9 are plan 4.3; the rest are what the
implementation found necessary and are covered by `canonicalize.test.ts`):

1. No whitespace at the start or end of a text block, a line (after a hard break) or a mark other than
   `code`; the whitespace moves outside the mark. Code is exempt: a code block and a `code`-marked text
   are never trimmed or split. Hard breaks never start or end a block. A tab outside code is a space.
2. Empty paragraphs are removed, except the one an otherwise empty document or container needs and a list
   item's required first paragraph (an item that starts with a block keeps an empty first paragraph).
3. Adjacent lists of one kind (`bulletList`, `orderedList`, `taskList`) merge into the first.
4. Tables are rectangular: merged cells split (the content stays in the first), short rows are padded
   with empty cells, the first row is `tableHeader` cells and the other rows `tableCell` cells, and each
   column takes the `align` of its first cell.
5. Heading levels above 3 are 3. A heading is one line: hard breaks become spaces.
6. A chip label ADR-0008 rejects (empty, more than 200 code points, containing `]]` or a line break) is
   dropped, and so is one that ends with `]`. A label may contain `|`.
7. A `link` mark whose href fails `isAllowedHref` is removed; its text stays.
8. A line break inside inline text becomes a hard break; inside a code span it becomes a space.
9. A `codeBlock` with language `harness-embed` whose text (minus one trailing newline) is a ref
   `parseRef` accepts becomes an `entityCard`; one with language `harness-subpage` and a page key `N-<n>`
   becomes a `childPage`. An `entityCard` or `childPage` with an invalid ref is written as that code block.

Beyond the plan:

- A paragraph that is one link to `harness-file:<uuid>` around plain text is a `harnessFile`.
- A chip carries no `link` or `code` mark; an invalid `entityRef.ref` becomes its text.
- A mention that the `@handle` scanner would read differently, because of the characters next to it
  with the same marks, becomes text; `user_id` is not carried; an invalid handle becomes text.
- A task item with only an empty paragraph is written `- [ ]`; other empty-first items are a bare marker.
- A code block language that cannot be an info string (spaces, backticks) is dropped. Code (block and
  span) inside a list item has tabs written as four spaces, because marked expands them.
- In a table cell, code or a chip label with a backslash before a pipe cannot be written (the cell
  splitter would end the cell), so the `code` mark or the label is dropped.
- In a table cell, a `|` in a link destination (`[text](dest)`, `[text](<dest>)` or `<autolink>`) is
  written `\|`; the cell splitter removes the backslash before the inline parse. An autolink whose href
  has a backslash before a pipe cannot be written (autolinks have no escapes), so it takes the
  `[text](<dest>)` form.
- An image alt, caption and file name are single lines; a `details` summary is plain one-line text.
- `entityCard.display` is not carried (always `card`).

## What the parser does that the plan leaves open

- Soft line breaks read as a space (`a\nb` is `a b`); two trailing spaces or a backslash make a hard break.
- Entities (`&amp;`) are not decoded: raw HTML and entities are literal text. The serializer still writes
  an entity-like `&` as `\&`.
- A GFM `www.` autolink gets the absolute href as its text (`http://www.x`), so it round-trips as `<http://www.x>`.
- A line that starts like an HTML block (`<div>`) ends the paragraph before it (marked's paragraph rule).
- `[^1]: note` is a paragraph, not a link definition.
- `[ ]` and `[x]` alone in a list item are an empty task item.
- Tight and loose lists read the same; the serializer writes a blank line between items when any item has
  more than one block, and between the blocks of an item.

## Marks and nesting in the output

Marks open in an order chosen for CommonMark's flanking rules (the parser sorts by schema rank, so the
order never changes the document): `link`, `underline` and `highlight` outside `bold`, `italic` and
`strike`, then `code` innermost; among marks that open together the one that lasts longest is outermost.
Where runs overlap without nesting (bold, then bold and italic, then italic), the earlier mark closes and
the spans reopen italic-first: `**a*****b**c*`.

Known limits (not representable in CommonMark, so not in the property tests): `**`, `*` and `~~` need a
word character (or space) next to the text they touch, so bold, italic or strike around a code span, chip or
mention that sits directly against a letter outside, or bold together with strike against letters, does not
read back; a link around a chip is dropped because marked cannot nest `[[…]]` inside link text.
