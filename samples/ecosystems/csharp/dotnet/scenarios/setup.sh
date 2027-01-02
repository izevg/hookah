#!/bin/sh
set -eu

# Restore once in the disposable copy, before the hooks run with --no-restore.
dotnet restore Shop.slnx --nologo
