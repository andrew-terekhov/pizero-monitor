# Architecture

Two receivers share the monitor. `pizero-monitor-usb` handles **computer mode** (GUD, the Pi is the USB device) and
`pizero-monitor-net` handles **phone mode** (TCP, the Pi is the USB host). Each takes the monitor only while it has a picture.
Phone mode is described first, computer mode after it.

## Phone mode

GUD needs the picture source to be the USB host. A phone in that role has to supply power as well, and the first tests of
that failed (see [results](results.md)). With the roles reversed the Pi powers the phone, and the phone's USB
gadget already offers a network link, so the picture goes over TCP.

```mermaid
sequenceDiagram
  participant P as pizero-monitor-net (Pi)
  participant S as pizero-monitor-send (phone)
  participant D as pizero-monitor
  participant L as labwc
  P->>S: connect, hello with the monitor's size
  P->>S: second connection, for the pointer
  S->>D: output-on WIDTH HEIGHT
  D->>L: Super+F9, then size and position (wlr-randr)
  loop every change on the output
    S->>L: capture (ext-image-copy-capture, shared memory)
    L-->>S: pixels and damage rectangles
    S->>S: compare with the last sent picture, keep changed tiles
    S->>S: strips of up to 128 KiB of 32-bit pixels, RGB565 or XRGB8888, LZ4 on 4 threads
    S->>P: frame
    P->>P: unpack on 3 threads straight into a free buffer, queue page flip
    P-->>S: frame number (at most 2 frames in flight)
  end
  loop every pointer movement, independent of the picture
    L-->>S: position, hotspot, image if it changed
    S->>P: pointer message
    P->>P: move the hardware cursor plane
  end
  Note over S,D: connection lost for 5 s: output-off
```

| File | Responsibility |
|---|---|
| `sender/sender.c` | waits for the Pi, captures, finds changed tiles, compresses, sends |
| `sender/cursor.c` | sends the pointer on its own connection |
| `sender/sender-test.c` | test of change detection, colour depth and strips |
| `package/pizero-monitor` | installs, edits labwc's key bindings, creates, places and removes the output; the service's main loop |
| `receiver/src/bin/pizero-monitor-net.rs` | connects, checks and unpacks frames, shows them, follows the pointer |
| `receiver/src/display.rs` | page flips and the pointer plane (shared with computer mode) |

### Inside the sender and the receiver

```mermaid
flowchart LR
  subgraph phone["pizero-monitor-send (phone)"]
    cap["capture thread<br/>2 buffers"] -->|"pixels + damage"| diff["compare tiles with<br/>the picture the Pi has"]
    diff -->|"changed tiles"| depth["choose depth<br/>16 or 32 bits"]
    depth --> lz["strips, LZ4<br/>4 threads"]
    rest["tiles at rest<br/>sent with 16 bits"] -->|"after 0.2 s"| lz
    cur["pointer thread<br/>own Wayland connection"]
  end
  subgraph pi["pizero-monitor-net (Pi)"]
    read["reader thread"] --> dec["3 unpacking threads"]
    dec --> scan[("free scanout buffer")]
    dec --> shadow[("shadow frame")]
    shadow -->|"areas the buffer missed"| scan
    scan -->|"page flip"| kms["HDMI"]
    ptr["pointer thread"] -->|"cursor plane"| kms
  end
  lz ==>|"TCP: picture"| read
  cur ==>|"TCP: pointer"| ptr
```

### Protocol

All numbers are little-endian. Rectangles of one frame never overlap; the receiver checks that.

| Message | Layout |
|---|---|
| hello, Pi to phone | `u32` "PNH2", width, height ("PNH1": no pointer connection, the pointer is painted into the picture) |
| frame, phone to Pi | `u32` "PNS2", number, 0, strip count; then per strip `u16` x, y, w, h and `u32` length, where the top bit of w means 16 bits per pixel; then the strips' data |
| shown, Pi to phone | `u32` frame number |
| pointer connection, Pi to phone | `u32` "PNC1", once |
| pointer, phone to Pi | `u16` kind (0 hide, 1 move, 2 image), `i16` x, y of the top left corner, `u16` w, h; for an image then w×h premultiplied ARGB8888 |

A strip whose length equals its raw size is not compressed. TCP keepalive finds a pulled cable within seconds.

### How it stays fast

**Unpacking and painting are one step.** Each thread unpacks a strip into its own small buffer and copies it from there, still in the
CPU cache, to the free scanout buffer and to the shadow frame. Only areas the buffer missed while it was on screen are then
copied from the shadow frame. The strips are small so that three of them fit into the cache together.

**Damage is not change.** The menu panels of the Omarchy shell are full-screen transparent surfaces, and each redraw reports the
whole screen as damaged. The sender therefore keeps a copy of the picture the Pi has, compares the damaged area with it in
tiles of 64×16 pixels, and sends only tiles that differ. A frame without a difference is not sent at all.

**Colour depth follows content.** Flat areas, text and gradients normally go out with 32 bits per pixel: they compress well, and a
background that is slightly off is easy to see. Tiles in which more than half of the pixels differ from their left neighbour, as in
photos and video, go out with 16 bits, rounded to the nearest colour, if there are more than 256 KiB of them. When frames still
exceed 900 KB, that threshold falls step by step, and rises again later; completely flat tiles keep their exact colour even then. The sender remembers which tiles the Pi has only with
16 bits. A tile that has not changed for 0.2 s is sent again in full colour, in steps of 512 KiB and only while no other frame is on
its way. The Pi's screen always uses XRGB8888.

**The pointer is not part of the picture.** Painted into it, the pointer waits behind large frames, and the compositor copies
the whole screen out of the GPU for each movement. If something else, such as a screenshot tool, makes the compositor paint the
pointer into the picture, the sender hides the separate one meanwhile.

**DRM master.** Only one process can drive the monitor. Both receivers give up master right after start, and open the
device again when they have a picture, because without root only a fresh descriptor is sure to get it.

### Design decisions in phone mode

| Decision | Reason | Alternative |
|---|---|---|
| compare pixels on the phone | hovering a menu took 1.7 MB per frame and filled USB; the comparison is much cheaper than sending | trust the compositor's damage |
| pointer on its own connection and plane | it stays smooth while large frames are on their way | painted into the picture (`PIZERO_MONITOR_CURSOR=0`) |
| depth per tile, by content | a whole frame with 16 bits showed tinted rectangles on dark pages and a visible repaint afterwards | one depth for everything (`PIZERO_MONITOR_BPP=16` or `32`) |
| the Pi's screen always has 32 bits | tiles of both depths can be mixed | RGB565 screen: a full frame with 16 bits takes 9 instead of 19 ms, but no full colour |

# Computer mode

The host treats the Pi as a graphics card with one HDMI connector. The compositor renders to it as to any other
monitor. The kernel driver sends the changed areas over USB, and the Pi rebuilds the picture and flips it onto HDMI.

## Components

```mermaid
flowchart TB
  subgraph host["Host: PC now, phone later (stock software)"]
    comp["Wayland compositor<br/>Niri / labwc"]
    gud["gud kernel driver<br/>takes damage rectangles, splits into strips, LZ4"]
    comp -->|"atomic commit + FB_DAMAGE_CLIPS"| gud
  end
  subgraph pi["Raspberry Pi Zero 2 W"]
    dwc2["dwc2 USB controller<br/>gadget mode"]
    ffs["FunctionFS<br/>ep0 control, ep1 bulk OUT"]
    rx["pizero-monitor-usb<br/>(unprivileged)"]
    kms["vc4 DRM/KMS<br/>3 dumb buffers"]
    setup["pizero-monitor-gadget.service<br/>(root, once per boot)"]
    dwc2 --> ffs --> rx -->|"page flip"| kms
    setup -.->|"creates the gadget"| ffs
  end
  mon["HDMI monitor"]
  gud ==>|"USB 2.0 High Speed"| dwc2
  kms ==>|HDMI| mon
```

| File | Responsibility |
|---|---|
| `receiver/src/main.rs` | options, ep0 request handling, display on/off, clean shutdown |
| `receiver/src/gud.rs` | protocol constants, message layouts, validation of host input |
| `receiver/src/ffs.rs` | USB descriptors, ep0 events, queued bulk reads (Linux AIO), binding to the controller |
| `receiver/src/session.rs` | the pipeline for one display mode: reader, decoders, presenter |
| `receiver/src/display.rs` | modes and EDID, dumb buffers, page flips |

## Inside the receiver

```mermaid
flowchart LR
  ep0["ep0 thread<br/>announced strips"] -->|queue| usb["usb thread<br/>8 × 64 KiB reads"]
  usb -->|"compressed strip"| dec["3 decoder threads<br/>LZ4"]
  dec -->|"disjoint areas"| shadow[("shadow frame<br/>cached RAM")]
  shadow -->|"areas stale in this buffer"| pres["presenter thread"]
  pres --> bufs[("3 scanout buffers<br/>write-combined")]
  bufs -->|"flip at vblank"| hdmi["HDMI"]
  pres -.->|"frame taken"| usb
```

- **Shadow frame.** LZ4 reads back its own output, which is slow in write-combined memory. Strips are therefore
  unpacked into ordinary memory, and only changed areas are copied to a scanout buffer.
- **Three scanout buffers.** One is on screen, one may be waiting for vblank, one is free to paint. Each keeps its
  own list of areas that changed since it was last painted.
- **Back pressure.** Only a few strips are held at a time. When the Pi falls behind, it stops reading the bulk
  endpoint; the host's commit then takes longer, and the compositor slows down instead of building up a queue.

## One screen update

```mermaid
sequenceDiagram
  participant C as Compositor
  participant G as gud (host kernel)
  participant R as pizero-monitor-usb (Pi)
  participant H as HDMI
  C->>G: atomic commit with damage
  loop every strip of every damaged rectangle
    G->>G: copy and compress (up to 2 MiB of pixels)
    G->>R: SET_BUFFER on ep0 (position, size, length)
    G->>R: compressed pixels on the bulk endpoint
    R->>R: unpack while the next strip arrives
  end
  G-->>C: commit done, next frame may start
  R->>R: copy changed areas to a free buffer
  R->>H: page flip at vblank
```

The host works strictly in turn: it compresses a strip, sends it, waits, and only then starts the next one. Only the
Pi's side overlaps with the transfer.

### Where a frame ends

GUD has no end-of-frame marker. The receiver shows what it has when either of these happens:

1. **The host goes quiet:** nothing is announced or being decoded. After a strip that looks like part of a larger
   rectangle, it waits up to 12 ms for the next one.
2. **A new area overlaps one not shown yet:** this must be a newer frame, so the reader holds it back until the
   pending picture has been taken.

Areas that do not overlap can be shown together whichever frame they came from. This prevents tearing. One frame's
areas could still, in theory, land in two consecutive screen refreshes.

## Display lifecycle

```mermaid
stateDiagram-v2
  [*] --> Waiting: receiver starts, binds to USB
  Waiting --> Active: host sets a mode
  Active --> Waiting: host turns the output off
  Active --> Suspended: bus suspended
  Suspended --> Active: bus resumed
  Active --> Waiting: USB disconnected
  Suspended --> Waiting: USB reconnected
  Active --> Leaving: SIGTERM
  Leaving --> [*]: host has dropped the output, or 12 s passed
```

HDMI is switched off outside the active state so that the monitor can sleep. The Pi's `USB` and `PWR IN` ports share
their 5 V line, so an unplugged data cable is expected to look like a suspended bus.

On SIGTERM the receiver first reports the monitor as disconnected. The host polls that status every 10 seconds and
removes the output cleanly. If the receiver crashes, systemd restarts it after a second and the host sees a replug.

## Robustness and privileges

- Sizes and positions from the host are checked against the active mode before use; LZ4 output is bounds-checked
  and must have exactly the announced length.
- A transfer the host has given up on is cancelled and the endpoint is flushed.
- Root is needed only by the one-shot service that creates the USB gadget. The receiver runs as a user service.

## Design decisions

| Decision | Reason | Alternative |
|---|---|---|
| GUD instead of a custom sender (computer mode) | a real second monitor with native hotplug, same on x86_64 and AArch64, nothing to install on the host | screen capture + virtual output + TCP over USB Ethernet: more code, more copies |
| Lossless LZ4 on changed areas | sharp text, cheap to unpack, an idle screen sends nothing | continuous video encoding: suits video, costs the sender energy |
| 2 MiB strips | each strip costs about 2 ms of control traffic; 512 KiB strips made a full frame visibly slower | one strip per frame: no faster, higher latency |
| XRGB8888 by default | smooth gradients | RGB565: halves the raw data, but shows banding |
| DRM/KMS directly | no desktop on the Pi, up to 22 MB of memory | a compositor or player on the Pi |

## Possible extension: video

Full-screen video exceeds what lossless compression can fit into USB 2.0. A second USB function could carry a lossy
stream for such areas, decoded by the Pi's hardware. That needs a sender on the host and encoding there, so it is
worth building only if video matters. None of this is implemented.
