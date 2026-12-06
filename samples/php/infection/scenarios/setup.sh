#!/bin/sh
# Install the sample's locked tools before replaying any hooks.
set -eu
composer install --no-interaction --no-plugins --no-scripts --prefer-dist --no-progress
