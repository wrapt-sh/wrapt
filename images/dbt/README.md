# wrapt-dbt image

The container that runs the revenue dbt project (plan DT7b D6, ADR-0073 section 3). It is built from the repository root and tagged `wrapt-dbt:<12-char git sha>`.

## Contents

| What       | Detail                                                                                                                                                              |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Base       | `python:3.12.16-slim`, pinned by multi-arch index digest (linux/amd64 in CI, linux/arm64 on the Mac)                                                                |
| Tools      | `dbt-core==1.12.6`, `dbt-clickhouse==1.10.3`, and 64 exact pins in `requirements.txt` (the full closure, no hashes)                                                 |
| Project    | `dbt_project.yml`, `models/`, `macros/`, `tests/` of `crates/modules/revenue/dbt/`, read-only at `/opt/wrapt-dbt/project`. Not the seed, `src/` or `Cargo.toml` |
| Profile    | `profiles/profiles.yml`, profile `harness_revenue`, read-only at `/opt/wrapt-dbt/profiles`. It holds no secrets                                                 |
| User       | non-root, uid 10001. `/tmp/dbt` (target and logs) is the only writable place                                                                                        |
| Size       | about 261 MB                                                                                                                                                        |
| Entrypoint | `dbt`                                                                                                                                                               |

## requirements.txt

Regenerated on 2026-11-12 (first generated 2026-10-28 with dbt-core 1.10.23; the upgrade brings sqlparse 0.6.1) inside a throwaway `python:3.12.16-slim` container, so nothing is installed on the Mac: `pip install dbt-core==1.12.6 dbt-clickhouse==1.10.3 && pip freeze`. To upgrade, repeat that with the new top-level pins and replace the list.

## Environment

| Variable                                         | Meaning                                                                                                   |
| ------------------------------------------------ | --------------------------------------------------------------------------------------------------------- |
| `DBT_CLICKHOUSE_HOST`, `DBT_CLICKHOUSE_PORT`     | ClickHouse HTTP endpoint (defaults `127.0.0.1`, `8123`)                                                   |
| `DBT_CLICKHOUSE_USER`, `DBT_CLICKHOUSE_PASSWORD` | the dbt user (the password has no default)                                                                |
| `DBT_CLICKHOUSE_SECURE`                          | TLS to ClickHouse (default `false`; `true` in deployment)                                                 |
| `DBT_BUILD_SCHEMA`                               | target database. **Required**, no default                                                                 |
| `DBT_REPORTING_TIMEZONE`                         | ClickHouse `session_timezone`, so month boundaries follow it (default `Europe/London`) |

The image sets `DBT_VERSION_CHECK=false`, `DBT_SEND_ANONYMOUS_USAGE_STATS=false` and `DO_NOT_TRACK=1`.

## As a service

An installation (`wrapt server up --with-analytics`) starts the image as a service instead: `python /opt/wrapt-dbt/service/wrapt_dbt_service.py`. The server asks it over HTTP to run dbt, one run at a time, and reads the two result files. It accepts only the commands and variables a revenue build uses, answers only with the right token (except `/health`), and forgets its runs when it restarts (the server then starts the step again).

| Variable                   | Meaning                                                              |
| -------------------------- | -------------------------------------------------------------------- |
| `WRAPT_DBT_SERVICE_TOKEN`  | The token the server sends. **Required**, at least 32 characters     |
| `WRAPT_DBT_SERVICE_LISTEN` | Address and port (default `0.0.0.0:8700`)                            |
| `WRAPT_DBT_SERVICE_DIR`    | Where the runs keep dbt's `target` and logs (default `/tmp/dbt/runs`) |

## Notices

`/usr/share/doc/wrapt/` holds the licence of Wrapt, the list of Debian packages (`image-inventory.tsv`), the list of Python packages (`python-packages.tsv`) and the source notice. `dev/licences/images.json` lists the reviewed packages.

## Build and test

```sh
images/dbt/build.sh          # builds and prints the tag
images/dbt/tests/smoke.sh    # versions, non-root user, offline dbt parse, no stray profiles or .env
python3 -B images/dbt/tests/service_test.py   # the service, with a stand-in for dbt
images/dbt/tests/service-build.sh             # the service with dbt and ClickHouse (after run.sh schema and seed)
```

The smoke test reads the installed versions with `importlib.metadata`, because `dbt --version` looks up the latest release over the network.

## Running

`images/dbt/run.sh` runs the image against a ClickHouse container (the container's network namespace, `--network container:<name>`). Usage:

```
run.sh up | down | image | schema | seed [--reset] | dbt <args> | check | all
```

- `schema` applies the migrations of `wrapt-revenue-clickhouse`. It is for disposable servers only.
- `seed` loads `crates/modules/revenue/dbt/synthetic/`; `check` runs its `checks.sql`.
- `all` is `up`, `image`, `schema`, `seed --reset`, `dbt build --exclude tag:real_data`, `check`.
- Settings: `WRAPT_DBT_CH_CONTAINER` (default `wrapt-revenue-dbt-ch`, must start with `wrapt-`), `WRAPT_DBT_CH_PORT` (18123), `WRAPT_DBT_CH_USER` (`wrapt`), `WRAPT_DBT_CH_PASSWORD` (required), `DBT_BUILD_SCHEMA` (`revenue_b0`), `DBT_REPORTING_TIMEZONE`, `WRAPT_DBT_IMAGE`, `WRAPT_DBT_OUT` (`<repo>/target/dbt`, where dbt's target and logs land).

`run.sh --help` prints the full text.

## Network notes

- The container needs network access to ClickHouse only. Enforcing that (egress rules) is a deployment property (GO1, ADR-0016). Locally and in CI it joins the ClickHouse container's network namespace.
- `dbt --version` contacts PyPI to look up the latest release. No other command does. Anonymous usage statistics are off.

## `dbt debug`

`dbt debug` reports a git error, because the image has no git. No dbt packages are used, so nothing needs it. Use `dbt parse` or `dbt build` to check the setup.

## Licences and notices

A release publishes the target `image` as `ghcr.io/wrapt-sh/wrapt-dbt` (`docs/releasing.md`). `/usr/share/doc/wrapt/` in it holds `LICENSE`, `NOTICE`, `SOURCE-NOTICE.txt`, `image-inventory.tsv` (Debian packages) and `python-packages.tsv`. The corresponding source of the Debian packages is the release's `wrapt-dbt-<version>-<arch>-source.tar`.

- **Base and distribution:** `python:3.12.16-slim` is Debian-based (the Python images follow the current Debian stable; the digest in the Dockerfile fixes the exact release). Its Debian base utilities (bash, coreutils, glibc and the like) are GPL and LGPL; the Dockerfile installs no apt package of its own, and no ffmpeg or git.
- **Python packages:** the 64 pins in `requirements.txt`. The `licences` workflow's `python` job checks them against the allow-list (`dev/licences/gate.mjs`). Their licence texts are not collected into a notices file by OS1c (out of scope there); each package's `dist-info` inside the image carries its own `LICENSE`.
- **Our files:** Apache-2.0, like the rest of Wrapt (see `LICENSES.md`).
