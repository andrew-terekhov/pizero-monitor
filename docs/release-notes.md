First release of pizero-monitor: a second monitor for phones running Orchard Linux, through a Raspberry Pi Zero 2 W.

- Phone mode: a second labwc screen over the USB network, up to 1920×1200, with LZ4 compression, 32-bit colour and a separate hardware pointer.
- Computer mode: the Pi as a standard USB display (GUD) for Linux computers.
- `pizero-monitor` command to install, control, check and remove it.

**Testing status:** hardware tests were done with builds from source, on an iPhone XR with Orchard Linux and on an x86_64 PC. The packages
attached here and the installer have passed automated tests only and have not been tried on real devices yet.

If something does not work, run `pizero-monitor doctor`, and show its output and this repository to your AI coding agent, or open an issue.

See the [README](https://github.com/andrew-terekhov/pizero-monitor#install) for installation.
