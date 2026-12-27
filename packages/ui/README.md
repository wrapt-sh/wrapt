# @wrapt/ui

The Wrapt design system: tokens, a Tailwind theme generated from them, shadcn/ui components on Base UI, glyphs and an icon wrapper, and Storybook. It is a private workspace package; the app and every module import it as `@wrapt/ui` (ADR-0022).

## Commands

Run from the repository root.

| Command                                                    | What it does                                                           |
| ---------------------------------------------------------- | ---------------------------------------------------------------------- |
| `pnpm --filter @wrapt/ui storybook`                        | Storybook on `WRAPT_STORYBOOK_PORT` (default 6006); Light/Dark toolbar |
| `pnpm --filter @wrapt/ui storybook:build`                  | Static Storybook in `packages/ui/storybook-static` (gitignored)        |
| `pnpm --filter @wrapt/ui test`                             | Unit, jsdom and story tests (every story, in both themes, with axe)    |
| `pnpm --filter @wrapt/ui exec playwright install chromium` | One-time browser download for the story tests                          |
| `pnpm --filter @wrapt/ui theme:gen` / `theme:check`        | Regenerate `src/theme.gen.css` from `tokens.css` / fail on drift       |
| `pnpm --filter @wrapt/ui colors:check`                     | Colour-literal check over `apps/` and `packages/`                      |

## Rules (ADR-0022)

- Colour carries meaning and is never the only signal: pair it with a label, icon or shape.
- Every data view has four states (loading, empty, error, no access / not found; SHL-FR-100). One `h1` per view, `h3` for panels.
- Do not build a component in a module when `@wrapt/ui` has one. Extend by extraction: move the module's version here.
- Tokens only. No colour literals, no Tailwind palette classes, no `dark:` variants in components: `tokens.css` redefines the semantic tokens per theme.
- Icons render through `Icon`. Icon data may be imported from `lucide-react` (`import { Search } from 'lucide-react'`) and passed as `icon={Search}`; do not render lucide components directly.
- Glyphs (`StatusGlyph`, `PriorityGlyph`, `AgentMark`) need a `label`; `Logo` is decorative without one. `AgentMark` takes any agent id: `claude` and `codex` draw the vendors' logos (vendored from Lobe Icons, MIT, in `src/glyphs/agent-logos/`), `loop` the loop drawing, and any other id a neutral square with the label's first letter. Pass the agent's label ("Claude Code"), never letters.

## Boundaries

- Apps and modules import `@wrapt/ui` only; never `@base-ui/*`, `tailwindcss` or `@tailwindcss/*` from `src/`.
- Modules use the entry only. The shell alone imports `@wrapt/ui/styles.css` (in `main.tsx`).
- Enforced by ESLint and dependency-cruiser (`pnpm --filter web depcruise`).

## Command primitives

`CommandDialog`, `Command`, `CommandInput`, `CommandList`, `CommandGroup`, `CommandGroupLabel`,
`CommandItem`, `CommandEmpty`, `CommandStatus` and `CommandFooter` (`src/components/command.tsx`)
are the palette's building blocks. `CommandDialog` is a Base UI `Dialog`. The combobox inside it is
our own, not Base UI's `Autocomplete`. The ADR-0026 spike built the palette on `Autocomplete` first
and it failed checks 2 and 3 (selection stays put while server results merge; command sub-pages)
when held to Base UI's public API: Base UI 1.9 has no controlled highlighted item, so it keeps
the highlight by index and cannot keep the selection on the same item when results arrive, nor put
it back on a parent item when a sub-page is popped (ADR-0026, UI0 spike, option c). Ours follows
the WAI-ARIA combobox pattern with a listbox popup: focus stays in the input, which carries
`role="combobox"`, `aria-controls` and `aria-activedescendant`; options are `role="option"` in
labelled `role="group"` sections, with `aria-selected` and `data-highlighted` on the active one.

```tsx
<CommandDialog open={open} onOpenChange={setOpen} label="Command palette">
  <Command
    groups={groups} // [{ id, label, items: [{ id, ...yours }] }], ranked by the caller
    value={query}
    onValueChange={setQuery}
    activeId={activeId} // optional; or defaultActiveId. null is none
    onActiveIdChange={setActiveId}
    onSelect={(id, item) => run(item)} // Enter on the active item, or a click
    renderItem={(item, { active }) => <Row item={item} />}
  >
    <CommandInput aria-label="Search" placeholder="Search or run a command…" />
    <CommandStatus>{count} results</CommandStatus>
    <CommandEmpty>No results</CommandEmpty>
    <CommandList aria-label="Results" />
    <CommandFooter>…</CommandFooter>
  </Command>
</CommandDialog>
```

- **Keys:** Arrow Up and Down move (wrapping), Home and End go to the first and last item, Enter
  selects; everything else is typed. Esc is the dialog's. A pointer move over an option makes it
  active (not a scroll under a still pointer); a click selects.
- **Selection rule (ADR-0026):** `src/components/command-state.ts`, pure and unit-tested. When the
  groups change, the active id stays active if it is still present; if the user has not moved since
  the query changed, the first item is active; if the id is gone, the first item is active. With an
  empty query and no movement nothing is active until the user moves (or the caller passes
  `defaultActiveId`/`activeId`). A controlled `activeId` that the component did not report is the
  caller's choice and is kept (the sub-page story sets the parent item after Backspace).
- **Virtualisation:** `CommandList` virtualises above 50 items (`virtualize` overrides) with
  `@tanstack/react-virtual` over the flattened label and item rows; only the window is in the DOM,
  but every rendered group keeps its label and `role="group"`, and options carry `aria-setsize` and
  `aria-posinset` for the whole list.
- **Ids:** an option's DOM id is derived from the item id (hex of its UTF-8), so any string is safe.
- The scroll area is a tab stop (axe `scrollable-region-focusable`); pressing an option never takes
  focus from the input.

- **Multiple selection:** pass `multiselectable` and `selectedIds` to `Command` for a list where
  several options stay selected while the active row moves (`aria-multiselectable`, and
  `aria-selected` from `selectedIds`). Without them the active option is the selected one, as in
  the palette.

The stories in `command.stories.tsx` are the five UI0 checks (ADR-0026) and all run, in both
themes with the axe gate.

## Switch

`Switch` (`src/components/switch.tsx`) is the Base UI switch, restyled with tokens: `role="switch"`,
Space toggles, `aria-checked` carries the state (the thumb position is never the only signal). It
needs an accessible name, from a `<label htmlFor>` or `aria-label`. The track border is
`--line-control` (3:1) and turns `--primary` when on. The app uses it for the single-key shortcuts
switch in the help sheet.

```tsx
<Switch id="single-key" checked={on} onCheckedChange={setOn} />
<label htmlFor="single-key">Single-key shortcuts</label>
```

## Inputs

| Component  | Behaviour                                                                                                                                                                                                  |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Textarea` | Native textarea with token styling, forwarded ref and native props (`rows`, `disabled`, `aria-invalid`, keyboard events). Associate a label with `id`/`htmlFor`; the component supplies no name of its own |
| `Checkbox` | Base UI checkbox with token styling, `checked`, `onCheckedChange`, `indeterminate` and `disabled`. Space toggles it; a mixed value is exposed as `aria-checked="mixed"`. Supply a label or `aria-label`    |

## Markdown

`Markdown` is the read-only CommonMark/GFM renderer (`react-markdown` and `remark-gfm`). Pass
`markdown`, optional `className`, and host callbacks `renderRef(ref, label)` and
`renderMention(handle)` for `[[REF]]`, `[[REF|label]]` and `@handle` tokens. Tokens inside code,
URLs and link destinations, or email addresses, are left alone. The package fetches no entity or
people data.

Raw HTML is skipped; there is no `rehype-raw`. URLs allow only HTTP(S), mailto, local root paths
and fragments; protocol-relative URLs and unsafe schemes are dropped. HTTP(S) links open in a
new tab with `rel="noopener noreferrer nofollow"` and the full URL as their title. Images make
no request until the reader chooses “Image from host · Load”; invalid or relative image sources
show Image unavailable. Code blocks are plain text with a Copy button; syntax highlighting is a
follow-up. Keep the renderer behind a lazy screen boundary.

## Diff views

`FieldDiff` takes `rows` from an entity patch's `DiffDoc`: Field, Before, After, Source and
Confidence. It formats each `value_type`, marks list additions and removals per item, and shows
reviewer edits alongside the originally proposed value. Supply `renderValue` (return `undefined`
for the default), `renderRef` and `renderPerson` to render host-specific values. Source URLs link
only to HTTP(S), with the host visible; labels, quotes and values stay plain text. `caption` names
the table (default “Proposed field changes”).

`ProseDiff` compares `before` and `after` as Markdown source with whitespace preserved. `layout`
is `inline` by default or `side-by-side`, which becomes inline below 860 px. The focusable region
(`label`, default “Text changes”) supports `n`/`p` to move between changes. Pass `renderPreview`
(for example, `(markdown) => <Markdown markdown={markdown} />`) to offer a Preview toggle.
`wordDiff` exposes the same bounded comparison: over 60,000 combined characters, or a 50 ms /
2,000-token edit bound, it falls back to whole-text removal and insertion. Its last eight input
pairs are memoised. Fallback columns stack below 860 px.

Import these diff components and `wordDiff` only from lazily loaded code so `diff` stays out of
the initial bundle. They are exported from the `@wrapt/ui` entry.

## Meter, Spinner, SegmentedControl, CodeDiff

- `Meter` (`value` 0-100 or `null`, `label`): the mockup's 5 px usage bar. It is a `role="meter"` named by `label`; the fill turns
  warn above 60 % and bad above 90 % (`data-level="hot"` or `"full"`). With `null` there is no fill and the element is a labelled
  image ("<label>: not reported"); show "Not reported" text next to it.
- `Spinner` (`size` `sm` or `md`, `label`): a rotating ring in a `role="status"` with a visually hidden label; it stands still
  under `prefers-reduced-motion`.
- `SegmentedControl` (`options`, `value`, `onValueChange`, `label`): the mockup's `.seg`, a named group of `aria-pressed` buttons
  with an optional `icon` per option. Arrow keys, Home and End move focus (they do not change the value); disabled options are skipped.
- `CodeDiff` (`patch`, `path`, `defaultLayout?`): one file's unified diff on `@pierre/diffs`, stacked by default with a Stacked or
  Split toggle (split needs 1100 px). The region is named "Changes in <path>", the header button has `aria-expanded` and shows
  `+N` and `−N` as text, and changed lines carry `+` and `-` markers. Syntax colours and the diff surface use app tokens through
  CSS variables, so light and dark follow the theme. Above 3,000 changed lines the diff waits behind a "Load diff" button. The
  highlighter runs in a worker pool when the browser has workers. Import it only from lazily loaded code.

## Virtual rows

`useVirtualRows({ count, getScrollElement, estimateSize, threshold = 200, activeIndex, overscan = 5,
measure = false })` wraps TanStack Virtual. At or below the threshold it returns every row;
above it, only the viewport and overscan, plus `activeIndex` even outside the window so roving
focus stays on a mounted element.

Render the returned `items` at their `start` positions inside a container sized to `totalSize`;
`virtual` selects the layout. `scrollToIndex(index)` reveals a keyboard destination. For variable
heights, set `measure: true`, attach `measureElement` to each row and set `data-index` to its
index. The host supplies list/grid semantics, total counts and row indices. Inbox and comments
use this helper.

## Kanban

`Kanban` is a controlled board of `columns: {id, label, items: {id}[], count?}[]` with
`renderItem`, `itemLabel`, `columnLabel`, `canReorder(columnId)` and `onMove`.
Moves report `{itemId, from, to, beforeId, afterId}`; anchors are neighbours in the target
column, or `null` when reordering is disabled. Mouse drags activate on the card after
4 px, touch drags after a 250 ms press; a swipe scrolls. Keyboard users move through the
card menu or caller-provided shortcuts.
Every card offers Move to and, when enabled, Move up/down in its Actions menu, plus
caller-supplied `renderItemMenu` items. Open the menu by right-click, Shift+F10 or the
ContextMenu key from the card's content, or its Actions button (shown on hover/focus,
always reachable by Tab). There is no drag handle or keyboard drag sensor.
Columns are transparent, use the selected tint during a drag, and have a 250 px minimum.
Nested controls can opt out of pointer dragging with `data-no-drag`.
`renderColumnHeader` and `renderColumnFooter` provide slots for counts and paging. Callers
own the rendered bound (the Tasks board supplies at most 200 cards per column).

## Avatar

`Avatar({ name, seed, size, title })` (`AvatarProps` is exported too) draws the initials of `name`
(`initialsOf`, exported too) on a
per-person hue: pass the person's id as `seed` so the colour stays when the name changes. It is
decorative (`aria-hidden`); give its parent an accessible name when no name is rendered beside it.
The mockup sizes are `sm` (the default, 20 px with 8.5 px initials) and `lg` (26 px with 10 px
initials); both use weight 600 and .02em tracking. Pass the person's name as `title` for the native
tooltip. The colour comes from the
`[data-avatar]` rule in `tokens.css` over `--av-l --av-c --av-fg` and the hue in `--av-h`.
The formula matches the mockup, including foreground chroma 0.06. The story axe gate required
one intentional colour difference: background `--av-l` is 0.517 in light (mockup: 0.62) and 0.522
in dark (mockup: 0.56). These are the nearest thousandths that pass 4.5:1 across all 360 hues,
including sRGB rounding; chroma, foreground lightness and per-person hue are unchanged.

## Colour check

`colors:check` fails on hex and `rgb()`/`oklch()`-style literals, named colours in CSS values and Tailwind arbitrary colours, in code and strings (not comments). `tokens.css` and test files are skipped. A line that must keep a literal says why:

```ts
const probe = '#fff'; // color-check-ignore: contrast test needs a literal
```

The reason is required; the script reports how many lines it skipped.

## Add a token

1. Edit `src/tokens.css`. Add it to `:root` and to both dark blocks (the `prefers-color-scheme` block and `[data-theme="dark"]`); a test keeps those two identical.
2. Run `pnpm --filter @wrapt/ui theme:gen` and commit `src/theme.gen.css`. CI runs `theme:check`.
3. If it is a colour used as text or a control border, add its pair to `src/tokens/contrast-pairs.ts` (read by the contrast test), or an exemption with a reason.
4. Colour tokens appear in the Foundations stories automatically. A token with a new prefix is listed by the Foundations story that should show it (`src/foundations/tokens.stories.tsx`, `src/foundations/typography.stories.tsx`).

## Vendor a shadcn component

1. Copy the Base UI flavour of the component into `src/components/`.
2. Add a header comment: source component and registry date.
3. Restyle with tokens and Tailwind to the mockup (`mockup/styles.css`); set `data-slot`, forward `className` through `cn()`.
4. Export it from `src/index.ts` (the export test lists the public API).
5. Write `<name>.stories.tsx` with an `Open` story for overlays and a `States` story; a play test checks the keyboard path.

## Links

- ADR-0022: design system
- ADR-0025: frontend quality, testing, performance, errors

## ProseDiff

`ProseDiff` shows a word-level diff of two Markdown sources: `<ProseDiff before after layout? label? />`. Removed runs are
struck-through `<del>`, added runs underlined `<ins>`, each with a visually hidden "removed: " or "added: " prefix. The input is
rendered as text, never HTML, with whitespace preserved. `layout="split"` shows two panes and collapses to inline below
860 px. With the region focused, `n` and `p` move focus to the next and previous change.
