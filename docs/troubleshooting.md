# Troubleshooting

Start with `pizero-monitor doctor` on both devices. It names most of the causes below.

## The second screen does not appear (phone mode)

| Check | How |
|---|---|
| Is the service on? | on the phone: `pizero-monitor status`, then `pizero-monitor on` |
| Is the USB network up? | on the phone: `ip -4 addr` should show `172.16.42.1`; on the Pi: `ping 172.16.42.1` |
| Another address? | set `PIZERO_MONITOR_ADDR=ADDRESS` on the phone and `NET_ARGS=--connect ADDRESS:5600` on the Pi |
| Is the Pi the USB host? | the OTG adapter belongs in the port marked `USB`, and the Pi must have been rebooted after the installation |
| Does the Pi have an address? | on the Pi: `ip -4 addr` should show one on `usb0`. It comes from the phone, if the Pi asks for it (DHCP) |
| Is the monitor free? | a desktop on the Pi occupies it: `sudo systemctl set-default multi-user.target`, then reboot |

Messages in `pizero-monitor logs` on the phone:

| Message | Meaning |
|---|---|
| `labwc did not add the output` | Super+F9 did not reach labwc: check that `rc.xml` contains the `pizero-monitor` key bindings and that `wtype` works in the session |
| `compositor lacks a protocol` | labwc is too old for `ext-image-copy-capture-v1`; version 0.20.2 is known to work |
| `not a pizero-monitor receiver` | something else connected, or the two devices run different versions |
| `output has the wrong size` | labwc did not accept the monitor's size |
| `receiver gone` | the connection was lost; it is retried by itself |

## It is slow

- Set `PIZERO_MONITOR_STATS=1` on the phone, restart the service and watch `pizero-monitor logs`. `wire` near 30 MB/s means that USB is the
  limit; photos and video that change everywhere do that.
- `PIZERO_MONITOR_BPP=32` costs speed in such scenes. `auto` is usually the best choice.

## The phone loses charge

Expected under load: the Pi's port gives the phone only a limited current. Use a good power supply for the Pi. Do not add a second one
to the chain.

## Computer mode

- `pizero-monitor doctor host` from an unpacked release checks the computer. It needs the `gud` driver (`CONFIG_DRM_GUD`).
- Use a plain cable, without the OTG adapter, in the port marked `USB`.
- labwc ignores displays that are plugged in later if `WLR_DRM_DEVICES` is set.
- Niri 26.04 keeps a ghost output after the cable is pulled. Turn it off with `niri msg output HDMI-A-N off`.

## Going back

`pizero-monitor uninstall` on each device. The backups are `~/.config/labwc/rc.xml.before-pizero-monitor` on the phone and
`config.txt.before-pizero-monitor` next to the Pi's `config.txt`.
