# Boards: writes

The rules of the `wrapt-writes` skill hold for every call here.

| Tool                   | What to send                                                                                                                                                                                                                                                |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `boards.create_board`  | `idempotency_key`, optional `title`, `description`, `template` and `items` (`{items, layout}`). The token's policy can require review; a board you create is restricted to the person you act for.                                                          |
| `boards.add_items`     | `key`, `items` (1 to 20 of `sticky`, `text`, `shape`, `card`, `ref_card`, `frame`, `connector`; `tmp:` ids usable as connector ends and `p` parents), optional `layout` (`near`, `grid`). Pixels at 100%, origin top-left.                                  |
| `boards.update_items`  | `key` and `patches` (1 to 20), each with `id` and `expect` (the `hash` from `boards.read_items`); a stale `expect` rejects the whole batch with 409 and the current state. You cannot delete items.                                                         |
| `boards.arrange_items` | `key`, `items` (`{id, expect}`, up to 20), `layout` (`grid` with `cols`, `column` or `row`, optional `gap`), `idempotency_key`. Items keep the given order from the top-left of their bounds; locked items are skipped and listed. A stale `expect` is 409. |
| `boards.place_item`    | `key`, `item` (`{id, expect}`), `near` (item id), `side` (`right`, `left`, `above`, `below`), optional `gap`, `idempotency_key`. Moves clear of overlaps.                                                                                                   |
| `boards.fit_frame`     | `key`, `frame` (`{id, expect}`), `children` (every child of the frame, `{id, expect}`, at most 19), optional `padding`, `idempotency_key`. Children keep their world positions.                                                                             |
| `boards.revert_edit`   | `key` and the `revert_token` of your own earlier batch; changes people made since are listed as `conflicts`.                                                                                                                                                |

```sh
wrapt boards add B-3 --items stickies.json --reason 'Fictional clustering' --idempotency-key th14-board-1
wrapt boards update B-3 --patches patches.json --idempotency-key th14-board-2
```
