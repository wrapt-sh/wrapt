# shellcheck shell=sh
# Agent SDKs and console login shells share the same persistent session stores (ADR-0052).
export CLAUDE_CONFIG_DIR=/data/home/.claude CODEX_HOME=/data/home/.codex
