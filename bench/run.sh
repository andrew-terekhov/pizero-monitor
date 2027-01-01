#!/bin/bash
# bench/run.sh [scene...]   Runs scenes on the USB display, prints averages measured on the Pi and the PC, and
# photographs each scene to $SHOTS. Under bench/labwc-session.sh it uses labwc, otherwise Niri.
PI=${PI:?set PI=user@host}; SECS=${SECS:-6}; SHOTS=${SHOTS:-/tmp/pizero-monitor-shots}; CAM=${CAM:-/dev/video0}
mkdir -p "$SHOTS"; T=$(mktemp -d); CTL=$T/ctl
trap 'ssh -S $CTL -O exit $PI 2>/dev/null; rm -rf "$T"' EXIT
ssh -MNf -S $CTL $PI
CHROME="--no-first-run --ozone-platform=wayland --start-fullscreen"; MPV="--no-config --really-quiet --fs"
if [ -n "$XDG_LABWC" ]; then
  CHROME+=" --disable-gpu"; MPV+=" --vo=wlshm"
  focus() { :; }
else
  # The connector that belongs to the gud driver; its number changes on every replug.
  for c in /sys/class/drm/card*-*; do
    [ "$(basename "$(readlink -f "$c/device/device/driver")")" = gud ] && OUT=$(basename "$c" | cut -d- -f2-)
  done
  [ -n "$OUT" ] || { echo "no USB display"; exit 1; }
  main=$(niri msg --json focused-output | python3 -c 'import json,sys;print(json.load(sys.stdin)["name"])')
  focus() { niri msg action focus-monitor $1; }
fi
cd "$(dirname "$0")"
cpu() { awk '/^cpu /{print $2+$3+$4+$7+$8, $2+$3+$4+$5+$6+$7+$8}' /proc/stat; }
[ -f /tmp/pizero-monitor-video.mp4 ] || ffmpeg -loglevel error -f lavfi -i mandelbrot=s=1920x1080:r=60 -t 14 -pix_fmt yuv420p -crf 18 -preset veryfast /tmp/pizero-monitor-video.mp4
[ -f /tmp/pizero-monitor-noise.mp4 ] || ffmpeg -loglevel error -f lavfi -i "nullsrc=s=1920x1080:r=60,geq=random(1)*255:128:128" -t 2 -c:v libx264 -preset ultrafast -crf 20 /tmp/pizero-monitor-noise.mp4
for s in ${@:-static typing scroll window video noise}; do
  focus $OUT
  case $s in
    video|noise) mpv $MPV --loop /tmp/pizero-monitor-$s.mp4 & ;;
    *) chromium --user-data-dir=$T/chrome $CHROME --app="file://$PWD/scenes.html#$s" >/dev/null 2>&1 & ;;
  esac
  app=$!; sleep 3.5; focus $main
  [ -e "$CAM" ] && ffmpeg -loglevel error -y -f v4l2 -input_format mjpeg -video_size 1280x720 -i $CAM \
    -vf "select=gte(n\,45)" -frames:v 1 -update 1 "$SHOTS/$s.jpg" &
  read a0 t0 < <(cpu)
  ssh -S $CTL $PI "L=/run/user/\$(id -u)/pizero-monitor-usb.log; n=\$(wc -l <\$L); c() { awk '/^cpu /{print \$2+\$3+\$4+\$7+\$8, \$2+\$3+\$4+\$5+\$6+\$7+\$8}' /proc/stat; }
    a=\$(c); p=\$(pidof pizero-monitor-usb); sleep $SECS; b=\$(c); echo \"\$a \$b\" | awk '{printf \"picpu=%.0f\n\", 400*(\$3-\$1)/(\$4-\$2)}'; awk '/VmRSS/{print \"rss=\"\$2}' /proc/\$p/status; tail -n +\$((n+1)) \$L" > $T/$s
  read a1 t1 < <(cpu)
  kill $app; wait $app 2>/dev/null
  python3 - $s $T/$s $SECS $(( (a1-a0)*100*$(nproc)/(t1-t0) )) <<'PY'
import re,sys
name,path,secs,pc=sys.argv[1:]; secs=float(secs); txt=open(path).read()
rows=[{k:float(v) for k,v in re.findall(r"([\w]+)=([\d.]+)",l.replace("usb=","link=",1))} for l in txt.splitlines() if l.startswith("fps=")]
g=lambda k:sum(r[k] for r in rows)
w=lambda k:sum(r[k]*r["fps"] for r in rows)/max(g("fps"),1)
wire=g("wire")
print(f"{name:7} fps={g('fps')/secs:5.1f} raw={g('raw')/secs:6.1f}MB/s wire={wire/secs:5.2f}MB/s ratio={g('raw')/max(wire,1e-3):5.1f} "
 f"per frame: usb={w('usb'):5.1f} decode={w('decode'):5.1f} paint={w('paint'):4.1f} total={w('total'):5.1f}ms host={w('host'):.0f}MB/s "
 f"pi_cpu={re.search(r'picpu=(\d+)',txt)[1]}% rss={int(re.search(r'rss=(\d+)',txt)[1])/1024:.0f}MB pc_cpu={pc}% err={g('errors'):.0f}")
PY
done
