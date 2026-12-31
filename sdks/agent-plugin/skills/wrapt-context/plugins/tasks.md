# Tasks: reads

A task has a ref such as `T-205`. Search results give a short excerpt; read the full text with the tools below.

| Tool                                      | Use it to                                                                                                                                                                                        |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `tasks.search` / `tasks_search`           | Search with the Tasks DSL in `q`, for example `status:todo assignee:@me`, or a built-in or saved `view` id or name. View and caller filters are ANDed. Follow `next_cursor` with the same query. |
| `tasks.get` / `tasks_get`                 | Read fields, `version`, description, subtasks and links by `key`. Continue a long description with `description_cursor`.                                                                         |
| `tasks.branch_name` / `tasks_branch_name` | Get the same branch name the Tasks screen offers, without creating a branch.                                                                                                                     |

```sh
wrapt tasks search 'status:todo assignee:@me'
wrapt tasks get T-205
wrapt tasks branch T-205
```
