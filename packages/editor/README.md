# @wrapt/editor

The Wrapt rich-text editor: one TipTap 3 schema, Wrapt Markdown, and the Yjs binding of the `note` preset. It is a private, source-only workspace package. ADR-0027 owns the interface (props, presets, loading, golden fixtures). ADR-0033 owns the framework and the document format; its "As implemented" section records how this package was built and where it deviates.

Consumers:

- Comments and task descriptions (the shell, UI3, WK1) use the `comment`, `draft` and `description` presets. They take and emit Markdown.
- WK2 (Notes) uses the `note` preset with `collab`. It brings the `yrs` leader, persistence, pages and agent edits, and implements `CollabConnector` against the real server.
- The server's Rust converter (`wrapt-doc-format`, WK2) runs the same golden fixtures and must give the same results.

## Commands

Run from the repository root.

| Command                                                        | What it does                                                                                             |
| -------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `pnpm --filter @wrapt/editor test:unit`                        | Node and jsdom tests (schema, Markdown, collab, component, paste, scripts)                               |
| `pnpm --filter @wrapt/editor test:browser`                     | Real Chromium: browser tests and every story in both themes with axe                                     |
| `pnpm --filter @wrapt/editor exec playwright install chromium` | One-time browser download for the browser tests                                                          |
| `pnpm --filter @wrapt/editor storybook`                        | Storybook on `WRAPT_STORYBOOK_PORT` (default 6008); Light/Dark toolbar                                   |
| `pnpm --filter @wrapt/editor storybook:build`                  | Static Storybook in `packages/editor/storybook-static` (gitignored)                                      |
| `pnpm --filter @wrapt/editor build`                            | The per-preset size check (`scripts/check-size.ts`); it builds into `dist/size/` and exits 1 over budget |
| `pnpm --filter @wrapt/editor lint`                             | ESLint                                                                                                   |

## Entry points

| Import                   | What it holds                                                                                                     | Loads TipTap or Yjs  |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------- | -------------------- |
| `@wrapt/editor`          | The lazy `RichTextEditor` and the public types                                                                    | No, until it renders |
| `@wrapt/editor/markdown` | Headless Wrapt Markdown: parse, serialize, canonicalize. Pure; the same output in Node and in browsers            | `marked` only        |
| `@wrapt/editor/schema`   | The extension sets, `getWraptSchema`, the registry, `PRESETS`, `isAllowedHref`, `validateDoc`                     | Yes                  |
| `@wrapt/editor/collab`   | Yjs helpers: `jsonToYDoc`, `yDocToJSON`, `XML_FIELD`, the content guard, `collaborationExtensions`                | Yes                  |
| `@wrapt/editor/provider` | `createCollabClient`, the `WraptYProvider` for the collaboration socket (ADR-0032)                                | Yes (`yjs`)          |
| `@wrapt/editor/testing`  | `createMemoryNetwork`, an in-memory `CollabConnector`; `createCollabTestServer`, a stand-in for the socket server | Yes (`yjs`)          |

`@wrapt/editor` is the only entry an app imports in its initial bundle. It statically imports `react` and nothing else; a test reads its import graph with the TypeScript compiler API. Wrap `RichTextEditor` in `Suspense`: the implementation, TipTap, `marked` and (with `collab`) Yjs load on first render, and a skeleton of the preset's height shows meanwhile.

## The component

```tsx
import { RichTextEditor } from '@wrapt/editor';

<Suspense fallback={<EditorSkeleton />}>
  <RichTextEditor
    preset="comment"
    value={markdown}
    onChange={setMarkdown}
    onSubmit={(md) => post(md)}
    services={services}
  />
</Suspense>;
```

```ts
type EditorPreset = 'comment' | 'description' | 'draft' | 'note';

type RichTextEditorProps = {
  preset: EditorPreset;
  value?: string; // Markdown; ignored when collab is set
  collab?: { docRef: string; connect: CollabConnector; user: CollabUser }; // note only
  onChange?(markdown: string): void; // debounced 150 ms, flushed on blur and unmount, never under collab
  onSubmit?(markdown: string): void; // Mod-Enter; the pending onChange is flushed first
  maxLength?: number; // draft: live counter "123 / 280", "Over by 12"; typing past it is allowed
  placeholder?: string;
  autoFocus?: boolean; // the caret goes to the end once the editor is editable
  readOnly?: boolean; // no toolbar, aria-readonly
  ariaLabel?: string; // accessible name; falls back to placeholder, then the preset's name
  onContentError?(error: Error): void; // content the editor cannot represent without loss
  services: EditorHostServices;
};

type EditorHostServices = {
  searchRefs(q: string, signal: AbortSignal): Promise<RefSuggestion[]>; // the [[ picker of `note` (8 rows, debounced 150 ms)
  searchPeople(q: string, signal: AbortSignal): Promise<PersonSuggestion[]>; // the @ list of every preset (6 rows, debounced 150 ms)
  renderChip(ref: string): ReactNode; // the shell's EntityChip (a link, ADR-0027)
  renderEmbed?(ref: string): ReactNode; // cards; falls back to renderChip
  openRef(ref: string, mode: 'peek' | 'page'): void;
  uploadFile?(file: File): Promise<{ url: string; name: string }>; // `note`: toolbar button, paste, drop; returns { url: 'harness-file:<uuid>', name }
  fileUrl?(fileId: string): string | undefined; // no URL: a placeholder, nothing loads
};
```

How it behaves:

- **Value.** The editor starts from `parseMarkdown(value)`. When `value` later changes to something other than the Markdown it last emitted or received, the content is replaced without calling `onChange`. `onChange` receives canonical Markdown.
- **Chips.** `entityRef` renders `services.renderChip(ref)`. `entityCard` renders `renderEmbed?.(ref) ?? renderChip(ref)`. `childPage` renders a page icon and `renderChip(note_id)`. The chip wrapper is not interactive: the host chip is already a link, so a second button would nest interactive content and add a tab stop. ProseMirror opens chips instead: a click calls `openRef(ref, 'peek')`, Mod-click `'page'`, and the host link never navigates inside the editor. Enter on the focused link peeks. With a chip selected, Enter peeks and Mod-Enter opens the page; with no chip selected Mod-Enter is `onSubmit`.
- **Images and files.** `harnessImage` renders an `<img>` only when `fileUrl` returns a URL; otherwise a placeholder with the alt text. No external image ever loads.
- **Accessibility.** The editable element has `role="textbox"`, `aria-multiline`, an accessible name and `aria-readonly` when read-only. The toolbar is a `role="group"` named "Formatting" of icon buttons with labels and `aria-pressed`. Callouts say their variant in hidden text, not by colour alone. The draft counter is text, announced politely only when it crosses the limit.
- **Errors.** Content the editor cannot represent without loss (see the content guard) switches it to read-only, shows a `role="alert"` message above the content and calls `onContentError`.

## Presets

One schema (`harness-doc` v1) serves every preset. Parsing and serialization always use the full schema; a preset restricts what a person can **create** (toolbar, Markdown input rules, shortcuts and the paste filter), never what loads. Editing an agent's comment that contains a table therefore keeps the table. `PRESETS` in `@wrapt/editor/schema` and the registry list the same contents; a test keeps them equal.

| Preset        | A person can create                                                                             | Loads lazily                                           |
| ------------- | ----------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| `draft`       | Paragraphs, hard breaks, `@mention`, links                                                      | Nothing                                                |
| `comment`     | Draft, plus bold, italic, strike, code, bullet and numbered lists, code blocks, `[[ref]]` chips | Nothing                                                |
| `description` | Comment, plus headings 2 and 3, task lists, tables, quotes, rules, underline, highlight         | `tables`                                               |
| `note`        | Everything: headings 1 to 3, callouts, toggles, cards, child pages, images, files               | `tables`, `note` (uploads), and `collab` with `collab` |

### Typed chips and mentions

Two input rules turn typing into the nodes Markdown parsing creates. They call the parser's own functions (`matchEntityRef` of the chip tokenizer, `matchMention` of the server's handle grammar), so **typed = parsed**: a table test types each case and compares the document with `parseMarkdown` of the same text. They are in the base chunk and are attached to the `entityRef` and `mention` nodes, so preset gating removes them where the preset cannot create the node (`draft` has `@mention` only). Nothing converts in code spans or code blocks, in a read-only editor, and undo restores the typed text.

- **`[[REF]]`, `[[REF|label]]`**: the closing `]]` makes an `entityRef`. Case-insensitive inside the brackets: `[[t-205]]` becomes `T-205`. What the parser rejects (`[[nope]]`) stays text.
- **`@handle`**: a terminator makes a `mention` (`handle`, `user_id: null`; the server resolves it). Terminators are the characters a handle can never contain: whitespace and `, ; : ! ? ) ] } " '`. `.`, `_` and `-` never convert, because a handle may continue with them. At a terminator the longest mention `matchMention` recognises right before it converts, so `@maya.` then a space gives the mention `maya` followed by `.`. `maya@x.example` stays text. Enter is not a terminator (it splits the block), so `@maya` left at the end of a paragraph stays text; the server resolves it from the Markdown.

### The `@` people list (every preset with `mention`)

Typing `@` opens a listbox titled "People" under the caret with `services.searchPeople(query, signal)`, as the comment composer's list does. The `@` must not follow a word character (`a@b`, paths and addresses never open it); the query is the handle characters typed after it up to the caret (a bare `@` searches the empty query). Debounced 150 ms, the previous request aborted on every keystroke, at most 6 rows showing the name and `@handle`. A handle that mention extraction would cut (it ends in `.`, `_` or `-`) is listed with `aria-disabled` and the reason, and cannot be chosen. Up and Down move, Enter or Tab choose, Escape closes and keeps the text (it opens again at the next `@`), a click chooses. Choosing replaces `@query` with a `mention` node and a space, so the Markdown is `@handle ` (never `\@handle`). It is the same plugin, list component, ids and ARIA pattern as the `[[` picker; only one list is open at a time and the trigger nearest the caret wins. Not offered while the editor is read-only. The plugin lives in the base chunk because `comment`, `draft` and `description` use it.

### The `[[` picker (`note`)

Typing `[[` and a query opens a listbox under the caret with `services.searchRefs(query, signal)`: debounced 150 ms, the previous request aborted on every keystroke, no request for an empty query, at most 8 rows (ref, kind, title). Up and Down move (wrapping), Enter or Tab insert an `entityRef` and remove `[[query`, Escape closes and keeps the text (it opens again at the next `[[`), a click inserts. A failed request shows "Search failed" and the next keystroke retries. It is a small ProseMirror plugin (`src/react/ref-picker.ts`, shared with the `@` list) and a portal listbox (`RefPicker.tsx`), not `@tiptap/suggestion`. ARIA: while it is open the editable element has `aria-expanded="true"`, `aria-controls` (the listbox), `aria-haspopup`, `aria-autocomplete="list"` and `aria-activedescendant` (the active option), and its role is `combobox` (`aria-expanded` is not allowed on a `textbox`, and axe fails it; `aria-multiline` goes with the role); closed, it is the `textbox` again with none of these; the options are `role="option"` and a `role="status"` region announces the result count politely. The attributes are written onto the element directly because results arrive outside transactions. Enter and Tab keep their normal meaning when there are no rows.

### Uploads (`note`, with `services.uploadFile`)

A toolbar button "Insert image or file" (a hidden `multiple` file input), pasted files and dropped files. A paste that has text is a text paste, whatever else it carries (cells copied from a spreadsheet include a picture of themselves). Each file puts an "Uploading name…" widget (a decoration) at the caret or drop position and a polite `role="status"` message in the status region. The decoration is mapped through every transaction, remote Yjs ones included; when the result comes back the block is inserted at the mapped position (`harnessImage` for `image/png|jpeg|gif|webp|avif`, `harnessFile` for anything else, SVG included, with `name` and `size` of the `File`). If the place was deleted meanwhile, nothing is inserted. `uploadFile` must return `{ url: 'harness-file:<uuid>', name }`; the editor takes the id from the URL and refuses anything else with an alert. A failure removes the widget and shows a dismissible `role="alert"` with the error's message. Size and type limits are the host's. A read-only editor ignores pasted and dropped files and tells the browser not to open a dropped file. `description`, `comment` and `draft` never load uploads: they are part of the `note` lazy chunk (`src/react/note-chunk.ts`).

Typing `- [ ] ` or `[ ] ` makes a task, `## ` a heading, `> ` a quote and `` `code` `` a code span, in the presets that can create them. Content that arrives outside the preset is converted on paste: headings to paragraphs, tables to one paragraph per row, callouts and toggles to their content, cards and child pages to chips, images and files to their alt text or name.

## Wrapt Markdown

Wrapt Markdown is CommonMark plus GFM plus a few forms: `[[REF]]` and `[[REF|label]]` chips, `@handle` mentions, `> [!NOTE]` alerts (`NOTE`, `TIP`, `WARNING`, `CAUTION`), `<details><summary>`, `<u>` and `==highlight==`, ` ```harness-embed ` cards, ` ```harness-subpage ` child pages and `harness-file:<uuid>` images and files. All other HTML is literal text; entities are not decoded.

```ts
import {
  parseMarkdown,
  serializeMarkdown,
  canonicalizeDoc,
  normalizeMarkdown,
} from '@wrapt/editor/markdown';

parseMarkdown(md); // Markdown -> harness-doc JSON (ProseMirror JSON), in the canonical domain
serializeMarkdown(doc); // JSON -> canonical Markdown (canonicalizes first)
canonicalizeDoc(doc); // any valid document -> what Markdown can express; idempotent
normalizeMarkdown(md); // parse, then serialize
```

- Parsing uses a dedicated `marked` lexer with raw-HTML tokenizers disabled and our own converter (`@tiptap/markdown` is not used, ADR-0033). It never touches a DOM.
- Serialization is our own deterministic serializer with context-aware escaping. It is the reference the Rust serializer ports.
- Markdown cannot express every valid document. `canonicalizeDoc` maps a document into the **canonical domain**. For a document in it, `parse(serialize(doc))` equals `doc` (ignoring block ids, image `width`, file `size` and cell `colwidth`); for any valid document it equals `canonicalizeDoc(doc)`.
- Table cells hold one paragraph of inline content; every table is a GFM table (no HTML fallback).

The fallback table (what `*` bullets, setext headings, `_em_`, reference links, external images, unknown HTML, unknown alert kinds and similar become), the full list of `canonicalizeDoc` rules and the known limits of mark nesting are in [`fixtures/README.md`](fixtures/README.md). That file, with the cases under `fixtures/markdown/`, is the contract for the Rust converter: both implementations run every case. Prettier ignores the directory; never format those files.

## Collaboration (the `note` preset)

`collab={{ docRef, connect, user }}` makes the editor collaborative. The host supplies `connect`, a `CollabConnector`; WK2 implements it against the collaboration server (ADR-0032).

```ts
type CollabConnector = (session: {
  docRef: string;
  doc: Y.Doc;
  awareness: Awareness;
}) => CollabConnection;

type CollabConnection = {
  readonly status: 'connecting' | 'connected' | 'offline';
  readonly synced: boolean; // true once the first full sync is applied; never goes back to false
  subscribe(listener: (state: { status: CollabStatus; synced: boolean }) => void): () => void;
  destroy(): void; // leaves the room; afterwards nothing is delivered and no listener is called
};

type CollabUser = { id: string; name: string; color?: string }; // color: #rrggbb only
```

The contract:

- **Ownership.** The component creates the `Y.Doc` and the `Awareness`, calls `connect` once per editor, and on unmount calls `connection.destroy()` and then destroys the caret provider, the awareness and the doc. `connect` must not keep using them afterwards.
- **Field.** The document is the `Y.XmlFragment` named `default` (`XML_FIELD`), the field y-tiptap and the server's `yrs` leader share.
- **Read-only until synced.** The editor is read-only, with a "Loading…" placeholder, until `synced` is true, so nobody types into a document that is only empty because the server has not answered. Do not set `synced` before the server's state is applied.
- **Awareness.** The local state is `{ user: { id, name } }`, plus `color` only for a valid `#rrggbb`. `user.id` must be the session user (ADR-0032). Without `color`, remote carets and selections use a theme token `--s1` to `--s6`, picked from a hash of `user.id` so every client picks the same one. Carets follow the light and dark themes.
- **Undo.** Undo and redo are the collaboration `UndoManager`'s: they revert only the local user's changes.
- **Content.** `value`, `onChange` and the Markdown helpers play no part. Hosts persist the Y.Doc, and derive Markdown on the server.

`@wrapt/editor/testing` provides `createMemoryNetwork({ delivery })`, a stand-in server:

```ts
const net = createMemoryNetwork(); // delivery: 'sync' (default) | 'manual'
<RichTextEditor preset="note" collab={{ docRef: 'N-1', connect: net.connect, user }} … />
net.flush(); net.deliver(pick?); net.pending; net.setOnline(doc, false | true);
```

With `delivery: 'manual'` updates queue per recipient until `flush()` or `deliver()`, so a test can deliver in any order. `setOnline(doc, true)` resyncs by state vector.

### Collaboration provider

`@wrapt/editor/provider` is the `CollabConnector` for the real server (WK2a's `GET /api/v1/collab`, ADR-0032). Pure TypeScript, no React; load it lazily with the `note` preset.

```ts
const client = createCollabClient({ url: '/api/v1/collab' }); // one per tab
<RichTextEditor preset="note" collab={{ docRef: noteUuid, connect: client.connector, user }} … />
```

`createCollabClient({ url, WebSocket?, clock?, random?, backoff? })` owns one socket for every note the tab has joined. It opens with the first join, closes 60 s after the last leave, and reconnects with backoff (500 ms doubling to 30 s, ±20 % jitter) after any close but 4401, which ends every note with `closed: 'unauthenticated'`. `WebSocket`, `clock` (`{ now, setTimeout, clearTimeout }`) and `random` are injectable for tests. `client.close()` stops the client.

`docRef` is the note's UUID. The frame format is in `src/provider/frames.ts` and nowhere else (`kind | 16-byte note id | payload`).

The provider implements `CollabConnection` and adds:

| Member                     | Meaning                                                                                                                                                                                    |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `saveState`                | `saved`, `saving` or `offline` (no session for 5 s). `saved` is never shown while `unpersisted`                                                                                            |
| `unpersisted`              | A local change no `persisted` acknowledgement covers yet (waiting batch, offline edit, unacknowledged frame). A disconnect does not clear it. Navigation guards read this, not `saveState` |
| `rejected`                 | Unpersisted local content existed when the session became or joined read-only; the host should rebuild the document from the server                                                        |
| `access`                   | `{ role, readOnly, reason? }` from `joined` and `read_only`, or `null` before the first join                                                                                               |
| `warning`, `closed`        | `warning{large}`; the terminal close reason (`not_found`, `removed`, `trashed`, `disabled`, `unauthenticated`)                                                                             |
| `subscribeExtra(listener)` | Calls the listener when any of the members above changes                                                                                                                                   |
| `awarenessStates()`        | The other participants' states, including the server's synthetic agent entries                                                                                                             |
| `flush()`                  | Sends the change waiting in the 25 ms window at once                                                                                                                                       |

Read-only joins are receive-only: they send SyncStep1 and awareness, never SyncStep2 or Update. A promotion (read-only to writable) leaves and joins afresh. `destroy()` sends a waiting batch, the awareness removal and `leave`, then never calls a listener again.

`createCollabTestServer({ acks?: 'auto' | 'manual', flushMs?, defaultRole? })` from `@wrapt/editor/testing` implements the server side of the same protocol for tests, stories and mocks: `seed(noteId, docJSON)`, `setRole(noteId, userId, role)`, `socketFactory(userId)` (the `WebSocket` option of `createCollabClient`), `ack(...)` in manual mode, `close`, `dropSocket`, `closeSocket`, `refuseNextFrame`, `sendControl`, `setAwareness`, a `received` log and `doc(noteId)`. Deliveries run in microtasks; `await server.settle()` waits for them. `accept(userId, transport)` is the entry point for a socket you own (an MSW `client`, a real socket): frames the server sends go to `transport.send`, a server-side close to `transport.close(code)`, and you feed the client's frames to the returned `message` and call `closed` when the transport ends. It is test code; the Rust leader is the authority.

### The content guard

A guard scans the Y.Doc fragment before the editor binds and after every Y transaction. An element name, element attribute, mark name or mark attribute the schema does not know makes the session **incompatible**: every local document change is rejected, the `UndoManager` is cleared, undo and redo do nothing, and the editor turns read-only with an alert and calls `onContentError`. The Y.Doc is never modified. Without the guard, y-tiptap 3.0.10 would drop an unknown attribute on a known node and delete it from the Y.Doc on the next local edit, so an older client would destroy what a newer one wrote.

### Block ids

`id` is a global attribute on every block type. It is null in the Markdown presets and not part of Markdown. In `note`, UniqueID generates 10-character `[0-9a-z]` ids for local changes and ignores remote ones, so ids from a peer are kept. Blocks that arrive from Yjs without an id (an agent or the server wrote them) get one in a transaction of their own right after the update. WK2's Rust writer should write ids itself. After a concurrent split two blocks can share an id; that is tolerated, and ids are hints (ADR-0033 Decision 6).

### Known y-tiptap 3.0.10 defects

Pinned by tests, not worked around (details in ADR-0033 "As implemented"):

1. Two people typing into the same **empty** block at the same moment each create a `Y.XmlText`; on the next concurrent edit both clients fold the texts and a character is duplicated (`ab` + `x`/`y` gives `abxby` on both peers). `src/collab/concurrent-typing.dom.test.ts` pins it with `it.fails`, so the test fails once upstream fixes it. A server that seeds blocks avoids it for existing content.
2. Concurrent structural deletes can leave Y content the schema would reject (for example a task item without its paragraph) while the editor shows a repaired document; the next local edit writes the repair.
3. A block without an `id` made typing throw in y-tiptap's position tracking; the editor now gives such blocks an id (above).

## Styling

`src/editor.css` is plain CSS over the design tokens of `@wrapt/ui` (ADR-0022). No colour literals (`pnpm --filter @wrapt/ui colors:check` scans it; the two `color-mix()` tints carry a reason) and no Tailwind classes in `src/`. Chrome (toolbar buttons, icons) uses `@wrapt/ui`. Light and dark come from the tokens. The app imports `@wrapt/ui/styles.css` once; the editor's stylesheet loads with the implementation chunk.

| Class                                                  | What it is                                                                                        |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| `wrapt-editor` (`data-preset`, `data-readonly`)        | The frame; `wrapt-editor--loading` and `wrapt-skeleton` while loading                             |
| `wrapt-editor__content`, `wrapt-prose`                 | The editable surface (`wrapt-prose` is on the ProseMirror element)                                |
| `wrapt-toolbar`, `wrapt-alert`                         | Formatting group; content-error message                                                           |
| `wrapt-editor__footer`, `wrapt-counter` (`data-over`)  | Draft counter                                                                                     |
| `wrapt-ref`, `wrapt-card`, `wrapt-child-page`          | Chip, card and child-page node views                                                              |
| `wrapt-callout` (`data-variant`)                       | Callout                                                                                           |
| `harness-image`, `harness-file`                        | Image and file blocks                                                                             |
| `wrapt-caret`, `wrapt-caret__label`, `wrapt-selection` | Remote caret, its name tag, remote selection (`data-slot`)                                        |
| `wrapt-sr-only`                                        | Visually hidden text                                                                              |
| `wrapt-ref-picker`, `wrapt-upload`                     | The `[[` and `@` list (and its `__list`, `__option`, `__status` parts); the pending upload widget |

## Bundle size

Each non-collaborative preset must load in at most **180 KB gzip** (ADR-0027, ADR-0020). The size is everything the preset needs before the editor is usable: the entry and its static imports, the implementation chunk and its static imports, and the lazy chunks it loads (`tables` for `description` and `note`; `collab`, Yjs and awareness, and the `note` chunk with the uploads, for `note`). React, `react-dom` and `@wrapt/ui` are not counted: the app's initial bundle has them. `scripts/check-size.ts` builds the entry with Vite, reads the manifest, counts every chunk once and fails when `comment`, `draft` or `description` is over. Moving a module into another chunk a preset loads never lowers its total. A lazy import that no preset group claims is an error, so a new one cannot escape the check. `note` is reported only.

Measured on the WK2b branch (minified, gzip, 1 KB = 1000 bytes):

| Preset        | Chunks | JS KB | CSS KB | Total KB | Budget   |
| ------------- | -----: | ----: | -----: | -------: | -------- |
| `comment`     |      3 | 155.5 |    2.4 |    157.9 | 180      |
| `draft`       |      3 | 155.5 |    2.4 |    157.9 | 180      |
| `description` |      4 | 169.5 |    2.4 |    171.9 | 180      |
| `note`        |      8 | 223.5 |    2.4 |    225.9 | reported |

`pnpm --filter @wrapt/editor build` prints the current table. To stay under the line the schema uses the individual StarterKit extensions (not `@tiptap/starter-kit`) and a Wrapt `link` mark (not `@tiptap/extension-link`, which bundles `linkifyjs`).

## Testing

| Where                                          | What                                                                                                                                                          |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src/**/*.test.ts`, `scripts/*.test.ts`        | Node: schema, registry, Markdown (the golden fixtures, property tests), `createMemoryNetwork`, size check                                                     |
| `src/**/*.dom.test.ts`, `src/react/*.test.tsx` | jsdom: the component, paste, the content guard, awareness, undo, convergence (`src/react/test-utils.tsx` has `makeServices`, `editorIn`, `typeText`, `press`) |
| `src/*.browser.test.tsx`                       | Real Chromium: real keystrokes and clipboard events, collaborative undo, remote caret colours in both themes, focus indicator, name-tag contrast              |
| `src/*.stories.tsx`                            | Stories with `play` functions; every story runs in light and dark with axe (every violation fails)                                                            |

jsdom has no layout and no real input, so anything about typing, focus, clipboard or computed styles belongs in the browser tests. `src/test/browser-utils.ts` has the colour helpers (`tokenRgba`, `contrast`, `sameColor`).

## Adding a node

A node touches both converters, so it lands in one pull request with its Rust half.

1. **Registry.** Add the node to `schema/harness-doc.v1.json` (attributes with type, default and allowed values, its Markdown form, the presets that can create it) and to `PRESETS` in `src/schema/presets.ts`. The registry check dumps the ProseMirror schema and fails on any difference.
2. **Extension.** Add the TipTap node in `src/schema/` and to `wraptExtensions`; add a React node view in `src/react/nodeviews.tsx` if it needs one (node views change rendering, never the schema). Give it a block `id` in `src/schema/ids.ts` when it is a block.
3. **Markdown.** Add the parse tokenizer and converter (`src/markdown/parse.ts`), the canonical serializer (`serialize.ts`) with its escaping, and the `canonicalizeDoc` rule for documents that cannot be written as Markdown (`canonicalize.ts`).
4. **Fixtures.** Add cases under `fixtures/markdown/` (`canonical.md`, `expected.json`, and an `input.md` or `input.json` for every fallback), including a JSON-first case for text that looks like the new syntax. Update `fixtures/README.md` when the contract changes.
5. **Rust.** Update `wrapt-doc-format` and run the same fixtures there. WK2 owns the crate; until it exists, record the rule in `fixtures/README.md`.
6. **Collaboration.** The content guard knows nodes from the schema, so a new node is accepted in Y content once the schema has it. Older clients treat it as incompatible and go read-only; plan the rollout.
7. **Docs.** Update ADR-0033 ("As implemented") and add a changelog entry (AGENTS.md rule 1).

## Rules

- The schema, the registry and the Markdown dialect are one contract. A change to one without the others fails a test.
- Never import `@wrapt/editor/schema`, `/collab` or `/markdown` from code that runs in an app's initial bundle; use the lazy entry.
- Tokens only; no colour literals and no Tailwind in `src/`.
- Use fictional data only: `.example` domains, sample people such as Maya Ortiz and Tom Becker.
