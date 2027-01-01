# Results, 2026-12-24 and 2026-12-25

All measurements were made on real hardware with builds from source. The release packages and the installer have not been
tested on real devices yet.

## Computer mode

Test setup: CachyOS 7.3.10, Niri 26.04, RTX 3080 Ti; labwc 0.20.3 / wlroots 0.20.2 on an integrated Radeon 610M;
Pi Zero 2 W, Debian 13, kernel 6.18.65; Arzopa monitor over HDMI, 1920×1080@60. XRGB8888, LZ4, 2 MiB strips.

### Measurements

Averages over 4–6 s. "Frame" is the time from the first strip's announcement on the Pi to the page flip request.
Pi CPU is in percent of one core out of four (400 at most).

| Scene | FPS Niri | FPS labwc | USB, MB/s (Niri) | Frame, ms (Niri / labwc) | Pi CPU, % (Niri / labwc) |
|---|---:|---:|---:|---:|---:|
| Typing | 21* | 21* | 0.7 | 23 / 12 | 7 / 4 |
| Full-screen text scrolling | 25 | 30 | 13.5 | 48 / 46 | 94 / 120 |
| Moving an 800×500 window | 45 | 51 | 12.6 | 34 / 40 | 99 / 120 |
| Full-screen video | 12 | 9 | 33.7 | 120 / 154 | 61 / 48 |
| Noise (worst case) | 8 | — | 30.7 | 161 / — | 52 / — |

\* The rate at which the scene itself updates, not a limit.

- An idle screen sends no data. The `static` scene in `run.sh` also captures the window's opening animation.
- Usable USB 2.0 throughput is up to 38 MB/s.
- The receiver uses 9–22 MB of memory. No transfer errors occurred during the measurements.
- From a window's redraw to the webcam frame showing it: median 71–73 ms, range 46–111 ms (n=29, Niri). This
  includes the webcam itself (a frame every 34 ms, 5 ms exposure, readout), so it is an upper bound.
- RGB565: window 60 FPS, video 17 FPS, scrolling 30 FPS (labwc with `pixman`; XRGB8888 there: 41–45, 8–9, 26–31).
  The price is visible banding in gradients. Enable it with `--format rgb565`.
- With 512 KiB strips a solid-colour frame took 74–79 ms, and window movement on Niri ran at 26–28 FPS.

These runs used a test text that mixed Latin and Cyrillic words; the scenes are now English only.

Not measured: GPU load, energy use, and the share of host CPU used by `gud` itself.

### Limitations

- Full-screen video does not reach 30 FPS: USB 2.0 and lossless LZ4 are the limit.
- The panel's native 2560×1600 is not among the Pi's modes; the maximum is 1920×1200.
- **Niri 26.04** keeps a ghost output until the session restarts if USB is unplugged without warning:
  `device_removed()` looks the device up in sysfs, where it no longer exists. A new connection still works.
  Workaround: `niri msg output HDMI-A-N off`. The fix in `patches/` has been neither built nor tested.
- Not tested: physically replugging the cable with the current version, hotplug in labwc, HDMI hotplug.
- The current version of `bench/labwc-session.sh` was generalized after these measurements and has not been run on hardware.

## Phone mode

Measured on 2026-12-25: iPhone XR, Orchard Linux 7.4, labwc 0.20.2, 1920×1200, 6–10 s per scene. Latency runs from the end of the
capture to the queued page flip; rendering, reading back from the GPU and the wait for vblank come on top.

| Scene | FPS | Latency, average | Battery current |
|---|---|---|---|
| typing, 16 or 32 bpp | follows the input | 3 ms | about 0 |
| full-screen text scrolling, 16 bpp | 41–45 | 34–41 ms | −84 mA |
| the same, 32 bpp | 20–23 | 136–147 ms | −82 mA |
| test video, 16 bpp | 28–29 | 32–34 ms | −149 mA |
| pointer over the desktop, 16 bpp | 40–58 | 3–5 ms | — |
| full-screen fade over a photo wallpaper, 16 bpp | 14–16 | 180–210 ms | — |

These numbers come from the prototype, before the changes below. At 32
bpp the Pi was the limit (unpacking 27 ms plus painting 17 ms). The photo wallpaper compresses badly and fills USB.

### After the optimizations

Same day, same hardware. "Before" is the first complete version.

| What | Before | After |
|---|---|---|
| hovering a menu of the Omarchy shell | 16 FPS, 190 ms, 28.5 MB/s | mostly 25–45 FPS, 7–12 ms, under 1 MB/s |
| a full 32 bpp frame on the Pi | 27 + 17 ms (scrolling text) | 22 ms (synthetic text) |
| a full 16 bpp frame on the Pi | 9–10 ms on a 16 bpp screen (synthetic) | 19 ms on a 32 bpp screen |
| scrolling dense text, data per frame | — | 0.2 MB, all in 32 bpp |

- The menu row was measured while a person used the menu, with change detection only; the pointer was still part of the picture. The
  phone still redraws and captures the whole screen there, which is the likely limit now.
- In everyday use with the final version, the Pi logged up to 54 FPS and up to 60 pointer updates per second, with 9–11 ms of
  unpacking per frame in those busiest seconds.
- Pointer messages arrived every 16.1 ms (median; longest gap 20 ms) in a hidden session on the phone, without any picture frame.
- The picture rebuilt from the stream was identical to a screenshot, pixel for pixel, after scrolling coloured text and gradients. The last
  repaint with 32 bits came about 0.25 s after the movement ended.
- Battery current was not measured again. Full-screen video and photos that change everywhere are still limited by USB.

| Link | TCP | Ping, average / worst | Ping under load |
|---|---|---|---|
| USB network | 29.7 MB/s | 1.8 / 2.0 ms | 10 ms |
| Wi-Fi (the Pi has 2.4 GHz only) | 3.9 MB/s | 8.9 / 98.5 ms | 47 ms |

**Power.** Battery current at 100 % charge, with the phone's load not controlled: about −390 mA without power, about −105 mA and
+31 mA with the Pi fed from two different computer ports, +362 to +401 mA with the phone directly on a computer. So the
phone holds its charge at rest and slowly discharges under load. The likely limit is the 500 mA a USB host grants by default.
The Pi reported no undervoltage.

**What did not work: the phone as USB host.** A Pi powered from an unpowered hub on the phone did not get past the firmware
screen. Another hub, unbranded and with a power input, reset the phone as soon as it was plugged in; the cause is unknown.

Tested: receiver restart, loss of the receiver for 8 s (output removed, then back), the icon, pulling the cable, screen lock, a restart of the
Pi. Not tested: sleep, a rotated phone screen, long use, and computer mode with the receivers sharing the monitor.

## The phone as USB host with GUD (not pursued)

These notes predate phone mode.

The target is an iPhone XR with Orchard Linux and labwc.

1. Enable `CONFIG_DRM_GUD=m` in the kernel. It is off in the Orchard configs examined:
   `arch/arm64/configs/orchard_apple16k_defconfig` does not mention it, and the full `.config` of a 7.4.0 build says
   `is not set`. The source in `drivers/gpu/drm/gud` is present and its dependencies are enabled. The kernel installed
   on the phone has not been checked; `pizero-monitor doctor host` does that. The XR also needs USB host support
   (OrchardLinux/linux#611).
2. Do not set `WLR_DRM_DEVICES`: it stops wlroots from picking up hotplugged displays.
3. Connect the Pi and position the output with `wlr-randr` or `kanshi`.
4. Repeat the measurements. Unknown: how fast the kernel can read Asahi's buffers, and the energy cost of LZ4 on the A12.
5. Power: both the Pi and the phone need an external supply. The 5 V lines of the Pi's `USB` and `PWR IN` ports are
   connected, so the wiring must be worked out before the first connection.
6. If the same Pi is also used as a USB host, it needs an OTG adapter, which selects the role under `dr_mode=otg`. Host
   mode through `dwc2` instead of the previous `dwc_otg` is untested. To go back to the old driver, restore
   `config.txt.before-pizero-monitor`.
