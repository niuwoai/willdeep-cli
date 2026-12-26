#!/bin/sh
# Avoid starting Ruby on every Git invocation in the isolated delivery test.
set -eu
if [ "${1-}" = remote ] && [ "${2-}" = get-url ] && [ "${3-}" = --all ] &&
   { [ "${4-}" = upstream ] || { [ "${4-}" = --push ] && [ "${5-}" = upstream ]; }; }; then
  printf '%s\n' 'https://github.com/fixture/replay.git'
  exit 0
fi
export GIT_ALLOW_PROTOCOL=file
exec "${AUTOMATION_FIXTURE_GIT:?missing local git}" "$@"
