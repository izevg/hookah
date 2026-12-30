#!/bin/sh
# Configure and build the sample CMake project with a compilation database (no network).
set -eu
if ! command -v cmake >/dev/null 2>&1; then
  exit 0
fi
cxx_flag=""
if command -v clang++ >/dev/null 2>&1; then
  cxx_flag="-DCMAKE_CXX_COMPILER=clang++"
fi
if command -v ninja >/dev/null 2>&1; then
  cmake -S . -B build -G Ninja $cxx_flag -DCMAKE_EXPORT_COMPILE_COMMANDS=ON
else
  cmake -S . -B build $cxx_flag -DCMAKE_EXPORT_COMPILE_COMMANDS=ON
fi
cmake --build build --target math_test
