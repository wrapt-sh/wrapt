# wrapt-dbt (plan DT7b D6, ADR-0073). Build from the repository root:
#   docker build -f images/dbt/Dockerfile --build-arg GIT_SHA=<sha> .   (images/dbt/build.sh does this)
# The revenue dbt project is baked in; the profile is rendered from the environment and holds no
# secrets. The container needs network access to ClickHouse only.

# python:3.12.16-slim, multi-arch index digest (linux/amd64 in CI, linux/arm64 on the Mac).
FROM python:3.12.16-slim@sha256:6b25cbe6577518889d553cdd5a5da97d259348d8f6e45b527dd731caaba27a07

ARG GIT_SHA=unknown
LABEL org.opencontainers.image.revision=$GIT_SHA \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.title="wrapt-dbt" \
      org.opencontainers.image.description="dbt Core 1.12.6 + dbt-clickhouse 1.10.3 with the Wrapt revenue project"

ENV PIP_NO_CACHE_DIR=1 PIP_DISABLE_PIP_VERSION_CHECK=1 PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1

COPY images/dbt/requirements.txt /tmp/requirements.txt
RUN pip install --no-cache-dir -r /tmp/requirements.txt && rm /tmp/requirements.txt

COPY crates/modules/revenue/dbt/dbt_project.yml /opt/wrapt-dbt/project/dbt_project.yml
COPY crates/modules/revenue/dbt/models/ /opt/wrapt-dbt/project/models/
COPY crates/modules/revenue/dbt/macros/ /opt/wrapt-dbt/project/macros/
COPY crates/modules/revenue/dbt/tests/ /opt/wrapt-dbt/project/tests/
COPY images/dbt/profiles/profiles.yml /opt/wrapt-dbt/profiles/profiles.yml

# Fixed non-root user. /tmp/dbt (target and logs) is the only writable place.
RUN useradd --uid 10001 --user-group --no-create-home --shell /usr/sbin/nologin dbt \
    && mkdir -p /tmp/dbt && chown dbt:dbt /tmp/dbt \
    && chmod -R a-w /opt/wrapt-dbt

# No telemetry, no version check, no update ping.
ENV DBT_PROJECT_DIR=/opt/wrapt-dbt/project \
    DBT_PROFILES_DIR=/opt/wrapt-dbt/profiles \
    DBT_TARGET_PATH=/tmp/dbt/target \
    DBT_LOG_PATH=/tmp/dbt/logs \
    DBT_SEND_ANONYMOUS_USAGE_STATS=false \
    DBT_VERSION_CHECK=false \
    DO_NOT_TRACK=1 \
    HOME=/tmp/dbt

USER 10001:10001
WORKDIR /opt/wrapt-dbt/project
ENTRYPOINT ["dbt"]
