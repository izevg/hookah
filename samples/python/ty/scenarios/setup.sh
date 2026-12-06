#!/bin/sh
# Creates .venv from uv.lock (needs network on the first run).
set -eu
uv sync --frozen
