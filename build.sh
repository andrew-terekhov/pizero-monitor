#!/bin/sh
# Builds everything, runs the tests and packs the release into dist/. Needs only Docker.
set -e
cd "$(dirname "$0")"
docker build -q -t pizero-monitor-build - < Dockerfile
docker run --rm -v "$PWD:/src" -v pizero-monitor-cargo:/usr/local/cargo/registry -w /src \
  -e HOST_UID="$(id -u):$(id -g)" pizero-monitor-build sh -c 'sh scripts/build-in-docker.sh; s=$?; chown -R $HOST_UID build dist receiver/target; exit $s'
docker run --rm -v "$PWD:/src:ro" pizero-monitor-build bash /src/tests/cli-test.sh
ls -l dist
