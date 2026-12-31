# Notes: reads

A page has a ref such as `N-7`, and `N-7#b7f3` points at one of its blocks. Search results give a short excerpt; read the full text with the tools below.

| Tool                            | Use it to                                                                                                                                                                                                               |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `notes.search` / `notes_search` | Find pages and section anchors with `query`; needs both `notes:read` and `search:read`.                                                                                                                                 |
| `notes.get` / `notes_get`       | Read properties and a Markdown window in `body.text`. Select a `section`, follow `next_cursor` using `cursor`, and pass `min_version` after a write for read-your-writes. `include` can add `comments` and `backlinks`. |
| `notes.list` / `notes_list`     | Browse a space's tree with `space_id`, a page's children with `parent`, or readable spaces with neither.                                                                                                                |

```sh
wrapt notes search 'release checklist'
wrapt notes get N-7 --include comments,backlinks
wrapt notes get N-7 --cursor '<next_cursor>' --min-version 12
wrapt notes export N-7 --format md
```
