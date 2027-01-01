#!/bin/bash
# Downloads the pizero-monitor release, checks it and starts its installer.
#   install.sh pi|phone [--yes]
# build.sh fills in the version and the checksum; use the copy attached to the release.
set -euo pipefail
main() {
  local version=@VERSION@ sum=@SHA256@ name dir
  name=pizero-monitor-$version-aarch64
  case ${1:-} in pi|phone) ;; *) echo "usage: install.sh pi|phone [--yes]" >&2; exit 2 ;; esac
  dir=$(mktemp -d)
  # shellcheck disable=SC2064
  trap "rm -rf '$dir'" EXIT
  curl -fL --progress-bar -o "$dir/release.tar.gz" \
    "${PIZERO_MONITOR_URL:-https://github.com/andrew-terekhov/pizero-monitor/releases/download/v$version}/$name.tar.gz"
  echo "$sum  $dir/release.tar.gz" | sha256sum -c --quiet || { echo "checksum does not match, nothing was installed" >&2; exit 1; }
  tar -xzf "$dir/release.tar.gz" -C "$dir"
  "$dir/$name/pizero-monitor" install "$@"
}
main "$@"
