#!/bin/sh
# Prints the licences of everything that is linked into the release binaries.
set -e
cd "$(dirname "$0")/../receiver"
echo "The release binaries contain code from the projects below."
cargo tree --locked --target "$1" -e normal --prefix none -f '{p}|{l}' | sed 's/ (\*)$//; s/ (proc-macro)//' | sort -u | grep -v '^pizero-monitor ' |
while IFS='|' read -r crate license; do
  name=${crate% v*}; version=${crate##* v}
  printf '\n======== %s %s (%s)\n\n' "$name" "$version" "$license"
  dir=$(ls -d /usr/local/cargo/registry/src/*/"$name-$version")
  find "$dir" -maxdepth 1 \( -iname 'LICENSE*' -o -iname 'COPYING*' \) | sort | xargs -r cat
done
printf '\n======== Rust standard library (MIT OR Apache-2.0)\n\nCopyright (c) The Rust Project Contributors. https://github.com/rust-lang/rust/blob/master/COPYRIGHT\n'
printf '\n======== musl libc, linked into the receivers (MIT)\n\nCopyright (c) 2005-2020 Rich Felker, et al. https://git.musl-libc.org/cgit/musl/tree/COPYRIGHT\n'
printf '\n======== LZ4 library, linked into the sender (BSD-2-Clause)\n\n'
cat /usr/share/doc/liblz4-dev/copyright
printf '\n======== wayland-protocols, generated code in the sender (MIT)\n\n'
cat /usr/share/doc/wayland-protocols/copyright
