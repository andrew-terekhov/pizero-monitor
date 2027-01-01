#!/bin/sh
# Called by build.sh inside the image from Dockerfile.
set -e
cd /src
V=$(sed -n 's/^version = "\(.*\)"/\1/p' receiver/Cargo.toml | head -1)
T=aarch64-unknown-linux-musl
PKG=pizero-monitor-$V-aarch64
mkdir -p build receiver/target
rm -rf build/* dist; mkdir -p "build/$PKG/bin" build/proto dist

shellcheck -s bash -S warning package/pizero-monitor install.sh tests/cli-test.sh
shellcheck -S warning build.sh deploy.sh scripts/*.sh package/pi/gadget-setup

# Tests and the release use separate target directories, so they can run side by side.
(cd receiver && cargo test --locked -q --target-dir target/test) & rust_test=$!
(cd receiver && CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-Ctarget-cpu=cortex-a53" \
  cargo build --locked -q --release --target $T) & rust_build=$!

P=$(pkg-config --variable=pkgdatadir wayland-protocols)/staging
for x in ext-image-copy-capture ext-image-capture-source ext-foreign-toplevel-list; do
  wayland-scanner client-header "$P/$x/$x-v1.xml" build/proto/$x.h
  wayland-scanner private-code "$P/$x/$x-v1.xml" build/proto/$x.c
done
# LZ4 is linked in; libwayland-client comes from the phone.
aarch64-linux-gnu-gcc -O3 -Wall -Ibuild/proto -o "build/$PKG/bin/pizero-monitor-send" sender/sender.c sender/cursor.c build/proto/*.c \
  -l:liblz4.a -lwayland-client -lpthread
gcc -O3 -Wall -Ibuild/proto -Isender -o build/sender-test sender/sender-test.c sender/cursor.c build/proto/*.c -llz4 -lwayland-client -lpthread
build/sender-test

wait $rust_test
wait $rust_build
for b in usb net; do cp receiver/target/$T/release/pizero-monitor-$b "build/$PKG/bin/"; done
aarch64-linux-gnu-strip "build/$PKG"/bin/*

cp -r package/* LICENSE README.md "build/$PKG/"
chmod 755 "build/$PKG/pizero-monitor" "build/$PKG/pi/gadget-setup"
echo "$V" > "build/$PKG/VERSION"
sh scripts/licenses.sh $T > "build/$PKG/THIRD-PARTY-LICENSES"

tar -C build --sort=name --owner=0 --group=0 --numeric-owner --mtime=@"${SOURCE_DATE_EPOCH:-0}" -cf - "$PKG" | gzip -9n > "dist/$PKG.tar.gz"
SUM=$(sha256sum "dist/$PKG.tar.gz" | cut -d' ' -f1)
sed "s/@VERSION@/$V/; s/@SHA256@/$SUM/" install.sh > dist/install.sh
(cd dist && sha256sum "$PKG.tar.gz" install.sh > SHA256SUMS)
