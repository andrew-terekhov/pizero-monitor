#!/usr/bin/env python3
"""Flashes a fullscreen window on the focused output and finds the flashes in the webcam image.

Prints the delay from the client's redraw to the webcam frame that shows it. The webcam's own exposure and
readout are included, so this is an upper bound for the display path.
"""
import re, statistics, subprocess, sys, tempfile, time
import gi
for name, version in ("Gtk", "4.0"), ("Gdk", "4.0"), ("Graphene", "1.0"):
    gi.require_version(name, version)
from gi.repository import Gdk, GLib, Graphene, Gtk

N, PERIOD = 30, 600
flips = []

class Flash(Gtk.Widget):
    on = False
    def do_snapshot(self, s):
        c = Gdk.RGBA(); c.parse("white" if self.on else "black")
        s.append_color(c, Graphene.Rect().init(0, 0, self.get_width(), self.get_height()))
        if len(flips) == 0 or flips[-1][1] != self.on:
            flips.append((time.monotonic(), self.on))

def start(app):
    w = Gtk.ApplicationWindow(application=app, title="pizero-monitor-latency"); f = Flash()
    w.set_child(f); w.fullscreen(); w.present()
    def tick():
        f.on = not f.on; f.queue_draw()
        if len(flips) > N: app.quit(); return False
        return True
    GLib.timeout_add(PERIOD, tick)

log = tempfile.TemporaryFile("w+")  # a pipe would fill up while GTK runs
cam = subprocess.Popen(["ffmpeg", "-hide_banner", "-f", "v4l2", "-ts", "default", "-input_format", "mjpeg", "-framerate", "30",
    "-video_size", "640x480", "-i", sys.argv[1] if len(sys.argv) > 1 else "/dev/video0", "-copyts",
    "-frames:v", str(int(N * PERIOD / 1000 + 2) * 30), "-vf", "crop=iw/2:ih/2,format=gray,showinfo", "-f", "null", "-"], stderr=log, stdin=subprocess.DEVNULL)
app = Gtk.Application(application_id="local.pizero_monitor.latency"); app.connect("activate", start); app.run([])
cam.wait(timeout=30); log.seek(0)
frames = [(float(t), int(m)) for t, m in re.findall(r"pts_time:([\d.]+).*?mean:\[(\d+)", log.read())]
lo, hi = min(m for _, m in frames), max(m for _, m in frames); mid = (lo + hi) / 2
delays = {True: [], False: []}
for t, on in flips[2:]:
    hit = next((ft for ft, m in frames if ft > t and (m > mid) == on), None)
    if hit and hit - t < PERIOD / 1000: delays[on].append((hit - t) * 1000)
print(f"camera frames={len(frames)} interval={(frames[-1][0]-frames[0][0])/(len(frames)-1)*1000:.1f}ms levels={lo}..{hi}")
for on, d in delays.items():
    if d: print(f"to {'white' if on else 'black'}: n={len(d)} median={statistics.median(d):.0f}ms min={min(d):.0f} max={max(d):.0f}")
