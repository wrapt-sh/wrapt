# Boards: reads

A board has a ref such as `B-3`.

| Tool                                      | Use it to                                                                                                                                                                  |
| ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `boards.list` / `boards_list`             | List readable boards: `filter` (`all`, `mine`, `starred`, `templates`, `archived`), `sort`, `q`; follow `next_cursor`.                                                     |
| `boards.get` / `boards_get`               | Read a board `key` (`B-3`): your role, agent policy, counts and the outline of frames.                                                                                     |
| `boards.read_items` / `boards_read_items` | Read items by `ids`, `frame`, `region`, `type` or `q` as JSON (each item has a `hash` to send back as `expect`) or `format: "markdown"`; follow `continue` using `cursor`. |
| `boards.find` / `boards_find`             | Search board titles and item text with `query`; needs `boards:read` and `search:read`.                                                                                     |

```sh
wrapt boards list --filter mine
wrapt boards items B-3 --type sticky --outline
```
