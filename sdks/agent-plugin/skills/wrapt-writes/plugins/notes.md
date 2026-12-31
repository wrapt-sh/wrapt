# Notes: writes

The rules of the `wrapt-writes` skill hold for every call here.

| Tool                | What to send                                                                                                                                                       |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `notes.create`      | `title`, exactly one of `space_id` or `parent`, optional `markdown`, `icon` and `attach_to`. Destination and grant policies can require review.                    |
| `notes.edit`        | `key` and `ops`: `str_replace`, `insert`, `replace_section`, `append` or `replace_all`. `mode: "propose"` requests review; `base_version` is the document version. |
| `notes.attach`      | `key`, `op` (`attach` or `detach`) and a readable `target`.                                                                                                        |
| `notes.revert_edit` | `agent_edit_id` for an edit from your own source only. A read-only page refuses it; record-only policy records without reverting.                                  |

```sh
wrapt notes create --title 'Fictional follow-up' --parent N-7 --markdown page.md --idempotency-key th14-note-1
wrapt notes edit N-7 --ops edits.json --propose --idempotency-key th14-edit-1
wrapt notes edit N-7 --append appendix.md --idempotency-key th14-append-1
```
