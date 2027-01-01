# Notes for coding agents

pizero-monitor makes an HDMI monitor on a Raspberry Pi Zero 2 W a second screen for a phone (labwc) or a computer (`gud` driver).
Read `README.md` for usage, `docs/architecture.md` for design and protocol, and `docs/troubleshooting.md` for known problems.

## Where things are

- `sender/sender.c`, `sender/cursor.c`: run on the phone; capture, change detection, LZ4, TCP server on port 5600.
- `receiver/src/bin/pizero-monitor-net.rs`: phone mode on the Pi; TCP client, unpacking, page flips.
- `receiver/src/main.rs`, `gud.rs`, `ffs.rs`, `session.rs`: computer mode on the Pi; USB gadget speaking GUD.
- `receiver/src/display.rs`: DRM/KMS, shared by both receivers.
- `package/pizero-monitor`: installer, control and checks, and the phone service's main loop.

## Working on it

- `./build.sh` builds, runs all tests and writes `dist/`. Run it before you call a change finished.
- `tests/labwc-test.sh` runs the phone side against a real labwc in a container, without a screen or a Pi.
- `./deploy.sh pi|phone user@host` installs the result over SSH. The second monitor disappears for some seconds.
- The protocol has no version negotiation beyond its magic numbers. If you change a message, change sender, receiver, magic and docs together.
- The sender's `memcmp` and the receiver's unpacking are the hot paths. Measure with `PIZERO_MONITOR_STATS=1` and `NET_ARGS=--stats`.

## Be careful on real devices

- `dtoverlay=dwc2,dr_mode=otg` in the Pi's `config.txt` changes its USB driver. Ask the user before editing it or rebooting.
- Do not suggest USB hubs or a second power supply: the 5 V lines of the Pi's USB ports are connected.
- `rc.xml` is the user's own file. Keep the backup, and edit only between the `pizero-monitor` comments.
