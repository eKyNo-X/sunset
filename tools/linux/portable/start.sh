#!/bin/sh
# Starts the Sunset launcher of this package (the libraries are in lib/ beside it).
here="$(dirname "$(readlink -f "$0")")"
export SUNSET_LIB="${SUNSET_LIB:-$here/lib}" PATH="$here:$PATH"
exec "$here/sunset-launcher" "$@"
