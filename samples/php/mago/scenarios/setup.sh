#!/bin/sh
# Resolve the Composer wrapper's native binary before any hooks run.
set -eu
composer install --no-interaction --no-plugins --no-scripts --prefer-dist --no-progress
vendor/bin/mago --version
