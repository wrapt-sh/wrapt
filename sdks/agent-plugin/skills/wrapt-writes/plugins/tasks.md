# Tasks: writes

The rules of the `wrapt-writes` skill hold for every call here.

| Tool                     | What to send                                                                                                                    |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| `tasks.create`           | A title and common task fields. Agents suggest tasks (`mode: "suggest"`); a person accepts. Agents cannot use `mode: "create"`. |
| `tasks.update`           | `key`, a field `patch`, and `expected_version` from `tasks.get`. A stale version can conflict.                                  |
| `tasks.edit_description` | Targeted operations (`str_replace`, `insert`, `append`), or `replace_all` with `markdown` and `base_rev`.                       |
| `tasks.link`             | `key`, `expected_version`, `op` (`add` or `remove`), `kind` and `target` for a supported relation.                              |

`wrapt tasks update` fetches the current version when `--expected-version` is absent.

```sh
wrapt tasks create --title 'Fictional follow-up' --mode suggest --idempotency-key th14-task-1
wrapt tasks update T-205 --status in_progress --expected-version 7 --idempotency-key th14-update-1
```
