#!/bin/sh
# Configure the sample C project with Clang and a compilation database (no network).
set -eu
if ! command -v cmake >/dev/null 2>&1 || ! command -v clang >/dev/null 2>&1; then
  exit 0
fi
if command -v ninja >/dev/null 2>&1; then
  cmake -S . -B build -G Ninja -DCMAKE_C_COMPILER=clang -DCMAKE_EXPORT_COMPILE_COMMANDS=ON
else
  cmake -S . -B build -DCMAKE_C_COMPILER=clang -DCMAKE_EXPORT_COMPILE_COMMANDS=ON
fi
