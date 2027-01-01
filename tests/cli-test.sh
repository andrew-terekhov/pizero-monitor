#!/bin/bash
# Installs and removes the built release with stand-ins for systemd, labwc and the hardware. It overwrites system
# commands, so it runs only in the container that build.sh starts.
set -e
[ -e /.dockerenv ] && [ "$(id -u)" = 0 ] || { echo "run build.sh instead"; exit 1; }
B=/usr/local/bin
stub() { printf '#!/bin/sh\n%s\n' "$2" > "$B/$1"; chmod 755 "$B/$1"; }
touch /tmp/calls; chmod 666 /tmp/calls
stub uname '[ "$1" = -m ] && echo aarch64 || echo Linux'
for c in systemctl loginctl; do stub $c "echo \"$c \$*\" >> /tmp/calls"; done
for c in wlr-randr wtype pkill notify-send; do stub $c 'exit 0'; done
mkdir -p /boot/firmware; printf 'arm_64bit=1\n' > /boot/firmware/config.txt
useradd -m -G video tester; echo 'tester ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/tester

cat > /tmp/inner.sh <<'T'
set -e
export PIZERO_MONITOR_URL=file:///src/dist
CLI=~/.local/bin/pizero-monitor; RC=~/.config/labwc/rc.xml; LIB=~/.local/share/pizero-monitor
step() { echo "cli-test: $*"; }
refuse() { if "$@" </dev/null >/tmp/out 2>&1; then echo "should have failed: $*"; cat /tmp/out; exit 1; fi; }
same() { cmp "$1" "$2" || { diff "$1" "$2"; exit 1; }; }

step "a damaged download is refused"
mkdir /tmp/bad; echo x > /tmp/bad/"$(basename /src/dist/*.tar.gz)"
PIZERO_MONITOR_URL=file:///tmp/bad refuse bash /src/dist/install.sh phone --yes
[ ! -e $LIB ]

step "phone: nothing changes without rc.xml, with taken keys, or without a yes"
refuse bash /src/dist/install.sh phone --yes
mkdir -p ~/.config/labwc
printf '<?xml version="1.0"?>\n<labwc_config>\n  <keyboard>\n    <default />\n    <keybind key="W-F9"><action name="Close" /></keybind>\n  </keyboard>\n</labwc_config>\n' > $RC
refuse bash /src/dist/install.sh phone --yes
sed -i '/W-F9/d' $RC; cp $RC /tmp/rc
refuse setsid bash /src/dist/install.sh phone
same $RC /tmp/rc; [ ! -e $LIB ]

step "phone: install, install again, remove"
for i in 1 2; do bash /src/dist/install.sh phone --yes >/dev/null 2>&1; done
[ "$(grep -c 'output_name="PIZERO"' $RC)" = 2 ]
grep -q 'systemctl --user enable -q --now pizero-monitor' /tmp/calls
grep -q "^Exec=$HOME/.local/bin/pizero-monitor toggle" ~/.local/share/applications/pizero-monitor.desktop
[ "$($CLI version)" = "$(cat $LIB/VERSION)" ]
$CLI install phone --yes >/dev/null   # from the installed copy
refuse $CLI install pi --yes
$CLI help | grep -q doctor
$CLI doctor >/tmp/out || true; grep -q 'OK    key bindings' /tmp/out
$CLI uninstall --yes >/dev/null
same $RC /tmp/rc; same $RC.before-pizero-monitor /tmp/rc
[ -z "$(find ~/.local ~/.config -name '*pizero*' ! -name 'rc.xml.before*')" ]
refuse $CLI status

step "pi: nothing changes without a yes"
cp /boot/firmware/config.txt /tmp/config
refuse setsid bash /src/dist/install.sh pi
same /boot/firmware/config.txt /tmp/config; [ ! -e $LIB ]

step "pi: install, install again, remove"
: > /tmp/calls
bash /src/dist/install.sh pi --yes > /tmp/out 2>&1; grep -q 'Reboot the Pi' /tmp/out
! grep -q reboot /tmp/calls
bash /src/dist/install.sh pi --yes > /tmp/out 2>&1; grep -q 'Installed and running' /tmp/out
[ "$(grep -c '^dtoverlay=dwc2,dr_mode=otg' /boot/firmware/config.txt)" = 1 ]
same /boot/firmware/config.txt.before-pizero-monitor /tmp/config
grep -q "gadget-setup tester" /etc/systemd/system/pizero-monitor-gadget.service
grep -q "Before=user@$(id -u).service" /etc/systemd/system/pizero-monitor-gadget.service
[ -x /usr/local/lib/pizero-monitor/gadget-setup ]
grep -q 'loginctl enable-linger tester' /tmp/calls
$CLI doctor >/tmp/out || true; grep -q 'OK    config.txt' /tmp/out
$CLI uninstall --yes >/dev/null
! grep -q pizero-monitor /boot/firmware/config.txt
! grep -q '^dtoverlay' /boot/firmware/config.txt
[ ! -e /etc/systemd/system/pizero-monitor-gadget.service ] && [ ! -e /usr/local/lib/pizero-monitor ] && [ ! -e $LIB ]
step ok
T
sudo -u tester -H bash -e /tmp/inner.sh
