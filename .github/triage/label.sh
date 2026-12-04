#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Sets labels on the issue being triaged (its number is in ./issue,
# written by the workflow) and drops `triage`.
# Only the labels below are accepted, so issue text cannot steer the
# assistant into anything else.
#
#   .github/triage/label.sh bug android needs-info
set -euo pipefail

allowed=" bug enhancement question duplicate needs-info tv-report documentation android tv linux macos protocol "
ISSUE=$(cat "$(dirname "$0")/issue" 2>/dev/null || true)
[[ "$ISSUE" =~ ^[0-9]+$ ]] || { echo "bad issue number" >&2; exit 2; }

args=()
for label in "$@"; do
  if [[ "$allowed" != *" $label "* ]]; then
    echo "label not allowed: $label (allowed:$allowed)" >&2
    exit 2
  fi
  args+=(--add-label "$label")
done
gh issue edit "$ISSUE" "${args[@]}" --remove-label triage
