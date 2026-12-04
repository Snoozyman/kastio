#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Prints one of the user-facing documents, the only files triage may read.
#
#   .github/triage/doc.sh install-tv
set -euo pipefail

root="$(dirname "$0")/../.."
case "${1:-}" in
  readme) file=README.md ;;
  contributing) file=CONTRIBUTING.md ;;
  security) file=SECURITY.md ;;
  install-tv) file=docs/install-tv.md ;;
  # The website's setup steps, without the page's markup.
  site) sed -e 's/<[^>]*>//g' "$root/site/index.html" | grep -v '^\s*$' | sed -n '/Your screen/,$p'; exit ;;
  *) echo "usage: doc.sh readme|contributing|security|install-tv|site" >&2; exit 2 ;;
esac
cat "$root/$file"
