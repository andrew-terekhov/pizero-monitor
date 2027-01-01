#!/bin/bash
# bench/labwc-session.sh <command...>
# Takes the USB display away from Niri, runs labwc on it (the compositor of the phone, rendering on the
# GPU given by RENDER), runs the command with WAYLAND_DISPLAY pointing at labwc, then gives the display back.
# Build the image first: docker build -t pizero-monitor-labwc -f bench/labwc.Dockerfile bench
# Niri's config gets one temporary include line; input devices are not passed to the container.
set -e
CFG=~/.config/niri; TMP=$CFG/pizero-monitor-tmp.kdl; LINE='include "./pizero-monitor-tmp.kdl"'
RENDER=${RENDER:-/dev/dri/renderD129}; IMAGE=${IMAGE:-pizero-monitor-labwc}
for c in /dev/dri/by-path/*usb-*-card; do [ -e "$c" ] && LINK=$c; done
[ -n "$LINK" ] || { echo "no USB display"; exit 1; }
CARD=$(readlink -f "$LINK"); export XDG_LABWC=$(mktemp -d /tmp/pizero-monitor-labwc.XXXX); chmod 755 "$XDG_LABWC"
cleanup() {
  docker logs pizero-monitor-labwc > /tmp/pizero-monitor-labwc.log 2>&1 || true
  docker rm -f pizero-monitor-labwc >/dev/null 2>&1 || true
  sed -i "\|^$LINE\$|d" $CFG/config.kdl; rm -f $TMP
  docker run --rm -v "$XDG_LABWC:/d" --entrypoint sh "$IMAGE" -c 'rm -rf /d/*' || true; rmdir "$XDG_LABWC" || true
}
trap cleanup EXIT
echo "debug { ignore-drm-device \"$LINK\"; }" > $TMP
grep -qxF "$LINE" $CFG/config.kdl || echo "$LINE" >> $CFG/config.kdl
niri validate >/dev/null 2>&1 || { niri validate; exit 1; }
sleep 1.5
docker run -d --name pizero-monitor-labwc --device "$CARD" --device "$RENDER" --cap-add SYS_ADMIN \
  -v /run/udev:/run/udev:ro -v "$XDG_LABWC:/run/wl" -e XDG_RUNTIME_DIR=/run/wl \
  -e WLR_DRM_DEVICES="$CARD" -e WLR_RENDER_DRM_DEVICE="$RENDER" -e WLR_LIBINPUT_NO_DEVICES=1 \
  ${WLR_RENDERER:+-e WLR_RENDERER=$WLR_RENDERER} -e LIBSEAT_BACKEND=seatd -e SEATD_VTBOUND=0 \
  --entrypoint sh "$IMAGE" -c "umask 0; seatd -l error & sleep .3; exec labwc ${LABWC_ARGS:--d}" >/dev/null
for i in $(seq 30); do [ -S "$XDG_LABWC/wayland-0" ] && break; sleep .2; done
[ -S "$XDG_LABWC/wayland-0" ] || { docker logs pizero-monitor-labwc 2>&1 | tail -40; exit 1; }
WAYLAND_DISPLAY="$XDG_LABWC/wayland-0" "$@"
