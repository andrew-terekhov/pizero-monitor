# pizero-monitor

**A real second monitor for phones running Orchard Linux, through a Raspberry Pi Zero 2 W and one USB cable.**

Plug the phone into the Pi, and the Pi's HDMI monitor becomes a second screen of the phone's desktop. Windows move between
the two screens, and the phone's Bluetooth mouse and keyboard work on both. The name comes from the board that does the work.

It was developed on an **iPhone XR with Orchard Linux** and the labwc compositor. Nothing in the code is specific to that phone, so
[other Orchard devices](#will-it-work-on-my-device) should work too.

> **Status: early, version 0.1.0.** Both modes have been tested on real hardware, but only with builds from source. The release
> packages and the `pizero-monitor` installer have passed automated tests and **have not been tried on real devices yet**.

## Why it is nice

- **Full 32-bit picture.** Text, windows and gradients normally arrive with their exact colours. Only large photo-like areas
  drop to 16 bits while they move, and about a quarter of a second after they stop they are repainted in full colour.
- **Strong, lossless compression.** Only the 64×16 tiles whose pixels really changed are sent, packed with LZ4. A frame of scrolling
  dense text takes about 0.2 MB instead of 9.2 MB. An idle screen sends nothing.
- **Smooth.** Up to 54 frames per second at 1920×1200 in everyday use.
- **A pointer that does not lag.** It travels separately from the picture and is drawn by the Pi's display hardware, at up to 60
  updates per second, even while a large frame is on its way.
- **One cable.** The Pi powers the phone over the same cable. The phone holds its charge at rest and discharges slowly under load.
- **Plug and play.** The monitor appears when the Pi is connected and goes away about five seconds after the cable is pulled.
- **Small.** No desktop on the Pi and no kernel modules to build: two small Rust programs there, one C program on the phone.

All numbers come from [measurements](docs/results.md) on the iPhone XR. Full-screen video is the weak spot: about 28 FPS in 16-bit colour.

## How it works

```mermaid
flowchart LR
  subgraph phone["Phone: Orchard Linux, labwc"]
    A["second output"] -->|"capture"| B["find changed tiles,<br/>choose 16 or 32 bits,<br/>LZ4"]
    P["pointer"]
  end
  subgraph pi["Raspberry Pi Zero 2 W"]
    C["unpack straight into<br/>the screen buffer"] --> K["HDMI output"]
    Q["hardware pointer"] --> K
  end
  B ==>|"USB network"| C
  P ==>|"USB network"| Q
  K --> M["Monitor"]
```

1. The Pi connects to the phone over the USB network and reports the monitor's size.
2. The phone asks labwc for a virtual output of that size. To applications it is an ordinary monitor.
3. Each time something on it changes, the phone compares the new picture with the one the Pi already has, and sends the difference.
4. The Pi unpacks it on three cores straight into a free screen buffer and flips it onto HDMI without tearing.

There is also a **computer mode**: connected to a Linux computer with the `gud` kernel driver, the Pi acts as a standard USB display, and
nothing has to be installed on the computer. Both receivers run on the Pi, and the cable decides which one is used.

[Architecture](docs/architecture.md) has the details: protocol, threads, design decisions.

## Will it work on my device?

| Device | Mode | State |
|---|---|---|
| iPhone XR, Orchard Linux, labwc 0.20.2 | phone | **tested**, this is the development device |
| other Orchard devices with the same setup | phone | should work, **not tested** |
| PC with Niri or labwc | computer | **tested** on x86_64 |
| Orchard devices that can only be the USB host | computer | needs a kernel with `CONFIG_DRM_GUD`, which was off in the Orchard configs we looked at; **not tested** |

Phone mode needs, whatever the device:

- a 64-bit ARM system with glibc 2.38 or newer and systemd;
- labwc with `VirtualOutputAdd` and the `ext-image-copy-capture-v1` protocol;
- a USB port that works as a USB device and offers a network link. The expected address is `172.16.42.1`; it can be [changed](#settings).

`pizero-monitor doctor` checks most of this. If you try another device, please open an issue and tell us how it went.

## What you need

- Raspberry Pi Zero 2 W with 64-bit Raspberry Pi OS **Lite** (a desktop on the Pi would occupy the monitor)
- an HDMI monitor and a mini-HDMI cable or adapter; up to 1920×1200
- a power supply for the Pi
- a micro-USB OTG adapter and a USB-A to Lightning (or your device's) cable

```mermaid
flowchart LR
  PSU["Power supply"] -->|"PWR IN"| Pi["Pi Zero 2 W"]
  Pi -->|"USB port, OTG adapter, cable"| Phone
  Pi -->|"mini HDMI"| Monitor
```

> **Warning:** do not add a USB hub or a second power supply to this chain. The 5 V lines of the Pi's two USB ports are connected to each
> other, so power could flow back into the other device. One hub we tried reset the phone.

## Install

Run each command on the device itself, as the normal user. The script downloads the release, checks its SHA-256 and asks before it changes anything.

**1. On the Pi**

```sh
curl -fsSL https://github.com/andrew-terekhov/pizero-monitor/releases/download/v0.1.0/install.sh | bash -s -- pi
```

It uses `sudo`, adds `dtoverlay=dwc2,dr_mode=otg` to `config.txt` (with a backup) and needs one reboot.

**2. On the phone**

```sh
curl -fsSL https://github.com/andrew-terekhov/pizero-monitor/releases/download/v0.1.0/install.sh | bash -s -- phone
```

No root and no compiler needed, but these programs must be installed: `wlr-randr`, `jq`, `python3`, `wtype`. It adds Super+F9 and
Super+F10 to labwc's `rc.xml` (with a backup), because labwc creates virtual outputs only through key bindings.

**3. Connect the cable.** The second screen appears to the right of the phone's own.

For computer mode, install only on the Pi and plug the cable into its `USB` port, not `PWR IN`.

## Use

```
pizero-monitor on | off | toggle     switch the monitor (on the phone); "on" survives a restart
pizero-monitor status                what is running
pizero-monitor doctor                check this device and say what is missing
pizero-monitor logs                  follow the logs
pizero-monitor uninstall             remove everything except your settings
```

The "PiZero Monitor" icon in the phone's menu does the same as `toggle`. If the command is not found, use `~/.local/bin/pizero-monitor`.

### Settings

They go to `~/.config/pizero-monitor.env`, one `NAME=value` per line.

On the phone; apply them with `systemctl --user restart pizero-monitor`:

| Variable | Meaning | Default |
|---|---|---|
| `PIZERO_MONITOR_BPP` | `auto`, `32` (always full colour) or `16` (least data, visible banding) | `auto` |
| `PIZERO_MONITOR_ADDR` | the phone's address on the USB network | `172.16.42.1` |
| `PIZERO_MONITOR_CURSOR` | `0` paints the pointer into the picture | `1` |
| `PIZERO_MONITOR_STATS` | `1` logs statistics every second | `0` |

On the Pi; apply them with `systemctl --user restart pizero-monitor-net pizero-monitor-usb`:

| Variable | Options |
|---|---|
| `NET_ARGS` (phone mode) | `--stats`, `--connect ADDR:PORT` |
| `USB_ARGS` (computer mode) | `--stats`, `--format xrgb8888\|rgb565`, `--prefer WxH`, `--max-buffer-kib N`, `--no-lz4` |

## Something does not work?

1. Run `pizero-monitor doctor` on both devices, then `pizero-monitor logs`. [Troubleshooting](docs/troubleshooting.md) covers the usual causes.
2. **Show the code to your AI agent.** The project is small and documented, so a coding agent can read all of it and fix things on your device:

   > Clone https://github.com/andrew-terekhov/pizero-monitor and read AGENTS.md. The second monitor does not work on my device. Here is the
   > output of `pizero-monitor doctor` and the logs from the phone and the Pi. Find the cause and fix it.

3. Found a fix, or stuck? Open an issue or a pull request. Attach the `doctor` output.

## Good to know

- **The picture is not encrypted**, and any program at the other end of the USB cable can ask for it. While the mode is on, do not connect
  the phone to computers you do not trust.
- Sleep, a rotated phone screen and long use have not been tested.
- Resolution is limited to 1920×1200 by the Pi.

## Build from source

Needs only Docker. This builds everything, runs the tests and writes the release files to `dist/`:

```sh
git clone https://github.com/andrew-terekhov/pizero-monitor && cd pizero-monitor
./build.sh
./deploy.sh pi user@pi-address          # copy over SSH and install
./deploy.sh phone user@phone-address
```

| Path | Contents |
|---|---|
| `receiver/` | the two receivers for the Pi, in Rust |
| `sender/` | the phone's sender, in C |
| `package/` | the `pizero-monitor` command, services and everything else that is installed |
| `bench/` | scenes and scripts for measuring computer mode |
| `patches/` | a fix for Niri's handling of a pulled cable (untested; GPL-3.0-or-later, like Niri itself) |
| `docs/` | architecture, measurements, troubleshooting |

Ideas for later: hardware-decoded video, other compositors, encryption. Contributions are welcome.

## License

[MIT](LICENSE). Release packages also contain the licences of the libraries built into them.
