# @wrapt/board-engine

Framework-free core of Wrapt Boards (ADR-0100, ADR-0101): no React, no DOM. BD3 builds the UI on it.

- `model`: Yjs item model (`items` map, atomic geometry `g`), ids, fractional ranks, limits, validation, text fragments (`setPlainText`, `setRichText`, and `patchRichText`, which rewrites a fragment to given blocks with the least change so peers' typing merges; the web text editor writes through it inside `store.transact`, so the board's undo manager tracks text), delete with connector capture, the normalizer.
- `portable`: the `harness-board` v1 JSON (`schema/harness-board-v1.schema.json`, `fixtures/portable/`), Markdown subset converter, `toPortable` and `fromPortable`.
- `geometry`, `index-spatial`: rects, viewport maths, frames, `BoxIndex` (an R-tree with the `rbush` API) and `BoardIndex`.
- `snapping`, `router`: smart guides and grid; straight, elbow and curved connector routes.
- `painter`: Canvas 2D painter (`paintBoard`, `paintItem`, export, minimap) over a minimal `Ctx2D`.
- `store`: `BoardStore` (undo per user, selection, viewport), commands, clipboard.
- `tools`: pointer and keyboard state machines (`ToolController`) and the PRD-11 keymap.
- `@wrapt/board-engine/testing`: seeded RNG, `connectPeers`, `RecordingContext`.

Rules: a drag never writes to the document; one gesture is one transaction followed by `store.gestureEnd()`.
