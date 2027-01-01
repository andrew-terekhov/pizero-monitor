#!/bin/sh
# For development: copies the package built by build.sh to a device over SSH and installs it there.
#   deploy.sh pi|phone user@host [--yes]
set -e
cd "$(dirname "$0")"
[ $# -ge 2 ] || { echo "usage: deploy.sh pi|phone user@host [--yes]" >&2; exit 2; }
role=$1 host=$2; shift 2
file=$(ls dist/pizero-monitor-*-aarch64.tar.gz)
name=$(basename "$file" .tar.gz)
ssh "$host" 'rm -rf .cache/pizero-monitor-deploy; mkdir -p .cache/pizero-monitor-deploy; tar -xzf - -C .cache/pizero-monitor-deploy' < "$file"
ssh -t "$host" ".cache/pizero-monitor-deploy/$name/pizero-monitor install $role $*; s=\$?; rm -rf .cache/pizero-monitor-deploy; exit \$s"
