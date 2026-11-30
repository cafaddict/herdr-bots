#!/bin/sh
# A stand-in for the `gh` CLI, enough for the daemon's backlog test.
# `gh api user` answers "me". `gh search issues` prints $FAKE_GH_DIR/assigned.json for
# --assignee=@me and $FAKE_GH_DIR/unassigned.json for --no-assignee (`[]` when missing).
# Every call is appended to $FAKE_GH_DIR/calls.
set -eu
dir=${FAKE_GH_DIR:?}
mkdir -p "$dir"
printf '%s\n' "$*" >> "$dir/calls"
case "$1 ${2:-}" in
  "api user") echo me ;;
  "search issues")
    file=""
    for arg in "$@"; do
      case "$arg" in
        --assignee=@me) file="$dir/assigned.json" ;;
        --no-assignee) file="$dir/unassigned.json" ;;
      esac
    done
    if [ -n "$file" ] && [ -f "$file" ]; then cat "$file"; else echo '[]'; fi ;;
  "search prs") echo '[]' ;;
  *) echo "fake gh: unsupported: $*" >&2; exit 1 ;;
esac
