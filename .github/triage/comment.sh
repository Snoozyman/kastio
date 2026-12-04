#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Posts the one triage reply on the issue being triaged (its number is in
# ./issue, written by the workflow).
#
#   .github/triage/comment.sh "reply text"
set -euo pipefail

ISSUE=$(cat "$(dirname "$0")/issue" 2>/dev/null || true)
[[ "$ISSUE" =~ ^[0-9]+$ ]] || { echo "bad issue number" >&2; exit 2; }
[[ $# -eq 1 && -n "$1" ]] || { echo "usage: comment.sh <text>" >&2; exit 2; }
if [[ -e "$(dirname "$0")/commented" ]]; then
  echo "already replied once" >&2
  exit 2
fi
printf '%s\n\n<sub>Automated first reply. A maintainer reads every issue.</sub>\n' "$1" |
  gh issue comment "$ISSUE" --body-file -
touch "$(dirname "$0")/commented"
