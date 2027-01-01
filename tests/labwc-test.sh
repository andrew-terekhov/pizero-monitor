#!/bin/bash
# Runs the phone side against a real labwc without a screen, in a container, with a stand-in for the Pi.
# Run build.sh first, and once: docker build -t pizero-monitor-labwc -f bench/labwc.Dockerfile bench
# IMAGE selects another labwc image.
set -eu
cd "$(dirname "$0")/.."
IMAGE=${IMAGE:-pizero-monitor-labwc}

if [ "${1:-}" != inside ]; then
  # The release is for aarch64, so the sender is built again for this computer. build/ is replaced by every build.sh.
  docker run --rm -v "$PWD:/src" -u "$(id -u):$(id -g)" -w /src pizero-monitor-build sh -c \
    'gcc -O3 -Ibuild/proto -o build/sender-native sender/sender.c sender/cursor.c build/proto/*.c -l:liblz4.a -lwayland-client -lpthread'
  exec timeout 150 docker run --rm -v "$PWD:/src:ro" --entrypoint bash "$IMAGE" /src/tests/labwc-test.sh inside
fi

[ -e /.dockerenv ] || { echo "run this without arguments"; exit 1; }
pacman -Sy --noconfirm --needed wlr-randr wtype jq python procps-ng >/dev/null 2>&1 || { echo "could not install the tools"; exit 1; }
printf '#!/bin/sh\n[ "$1" = -m ] && echo aarch64 || /usr/bin/uname "$@"\n' > /usr/local/bin/uname
printf '#!/bin/sh\nexit 0\n' > /usr/local/bin/systemctl
chmod 755 /usr/local/bin/uname /usr/local/bin/systemctl
cp -r /src/build/pizero-monitor-*-aarch64 /opt/package
cp /src/build/sender-native /opt/package/bin/pizero-monitor-send
chmod -R a+rX /opt/package
useradd -m tester
install -d -o tester -m 700 /tmp/runtime

cat > /tmp/pi.py <<'P'
# Connects like the Pi, takes the first frame and checks the output.
import json, socket, struct, subprocess, sys, time
W, H = 1920, 1200
def connect():
    for _ in range(100):
        try:
            s = socket.create_connection(('127.0.0.1', 5600), 1); s.settimeout(10); return s
        except OSError: time.sleep(.1)
    sys.exit('the sender does not listen')
def read(s, n):
    b = b''
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c: sys.exit('the sender closed the connection')
        b += c
    return b
s = connect(); s.sendall(struct.pack('<III', 0x32484e50, W, H))
c = connect(); c.sendall(struct.pack('<I', 0x31434e50))
magic, number, _, n = struct.unpack('<4I', read(s, 16))
strips = [struct.unpack('<4HI', read(s, 12)) for _ in range(n)]
for x in strips: read(s, x[4])
s.sendall(struct.pack('<I', number))
assert magic == 0x32534e50 and sum((w & 0x7fff) * h for _, _, w, h, _ in strips) == W * H
out = next(o for o in json.loads(subprocess.check_output(['wlr-randr', '--json'])) if o['name'] == 'PIZERO')
mode = next(m for m in out['modes'] if m['current'])
assert out['enabled'] and (mode['width'], mode['height']) == (W, H), out
print(f'first frame complete: {n} strips, {sum(x[4] for x in strips)} bytes; output at {out["position"]}')
P
cat > /tmp/session.sh <<'I'
set -e
C=~/.local/bin/pizero-monitor
count() { wlr-randr | grep -c '^PIZERO ' || true; }
expect() { [ "$(count)" = "$1" ] && echo "ok: $2" || { echo "FAILED: $2"; kill "$LABWC_PID"; exit 1; }; }
trap 'kill "$LABWC_PID"' ERR
expect 0 "no second output at start"
$C serve & serve=$!
python3 /tmp/pi.py
expect 1 "the output outlives a short loss of the connection"
sleep 9
expect 0 "the output goes away after a long one"
python3 /tmp/pi.py
kill $serve
$C output-off
expect 0 "output-off removes the output"
echo "labwc-test: ok"
kill "$LABWC_PID"
I
su tester -c 'export PATH=/usr/local/bin:$PATH XDG_RUNTIME_DIR=/tmp/runtime PIZERO_MONITOR_ADDR=127.0.0.1
  export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
  mkdir -p ~/.config/labwc
  printf "<?xml version=\"1.0\"?>\n<labwc_config>\n  <keyboard>\n    <default />\n  </keyboard>\n</labwc_config>\n" > ~/.config/labwc/rc.xml
  /opt/package/pizero-monitor install phone --yes
  timeout 60 labwc -s "bash /tmp/session.sh"' 2>&1 | tee /tmp/log
grep -q '^labwc-test: ok$' /tmp/log
