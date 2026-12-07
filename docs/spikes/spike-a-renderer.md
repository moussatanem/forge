# Spike A: terminal renderer (xterm.js in Electron vs WebKitGTK)

Status: Linux done, macOS pending. Run analysed: `2026-12-07T16-29-22-906Z`.

Question: is xterm.js (WebGL renderer) in Electron fast enough for the terminal view, and does a
WebKit-based shell (Tauri) do better or worse? The answer decides whether the provisional UI
shell decision (D-003: Electron, Tauri as fallback) stands.

## Method

The benchmark is a dev-only page under `apps/desktop/bench/` that is never part of the app
bundle. It mounts one `@xterm/xterm` 6 terminal (fit and unicode11 addons, 14 px monospace,
128 x 42 cells in every target) with either the WebGL addon (`webgl`) or xterm's DOM renderer
(`dom`), runs three phases and returns a JSON report.

**Workload.** `bench/src/workload.ts` generates deterministic, seeded terminal output that looks
like real agent sessions: compiler and test-runner logs with 16/256/truecolor SGR, `ls --color`
listings, long wrapping lines, CJK wide characters, emoji, box drawing, combining marks and `\r`
progress bars.

**Metrics.**

| Phase | What is measured |
|---|---|
| Throughput | 32 MB of workload written in 64 KB chunks, 3 repetitions. Writes use watermark flow control (pause above 512 KB pending, resume below 128 KB), the same scheme the daemon stream will use. MB/s = bytes / (first write → first animation frame after the last chunk is parsed). Reported: median of the 3 reps. |
| Frame pacing | `requestAnimationFrame` timestamps during each flood: fps, janky frames (gap > 2 vsyncs at 60 Hz, 33.4 ms), max frame gap. The table shows the worst rep. |
| Latency | 1000 single-character writes (after 50 warm-up writes), each at a random phase of the frame (random 0–16 ms delay after a frame), like typing. `write→render`: `term.write()` until xterm's `onRender` (rows drawn by the renderer). `write→next frame`: until the next `requestAnimationFrame` after `onRender`. |
| Memory | Process tree memory before and after the run; JS heap after filling 10 000 lines of scrollback (Chromium only). |

Neither latency metric is "glyph on screen": the harness has no compositor presentation
timestamp. In Chromium, `onRender` runs inside a frame callback, so a `requestAnimationFrame`
requested from it lands one full frame later by construction (`write→next frame` ≈
`write→render` + 16.7 ms in every Chromium row). The real keystroke-to-pixel time lies between
the two numbers. The keystroke path through the daemon (input event, RPC, PTY echo) is not
included either.

**Targets.**

| Target | What runs |
|---|---|
| `electron-wayland`, `electron-x11` | Electron 45.6.1 (Chromium 156) with `--ozone-platform=wayland` / `x11`, window created with the same `webPreferences` as the real app (`contextIsolation`, `sandbox`, no `nodeIntegration`). |
| `webkit-wayland`, `webkit-x11` | Playwright WebKit (WebKitGTK, GTK4 MiniBrowser, reports `Version/27.2`) with `GDK_BACKEND=wayland` / `x11`. Stand-in for Tauri's `webkit2gtk-4.1`. |
| `chrome-wayland`, `chrome-x11` | Installed Google Chrome 149 via Playwright, OS sandbox on. Same Blink/Viz/ANGLE stack as Electron without Electron; a control. |

**Display.** All targets ran with `--headless-compositor`: the runner starts a private headless
GNOME Shell (mutter, `--virtual-monitor 1920x1080@60`) with its own D-Bus session, XDG dirs and
runtime dir under the system temp dir, so no window opens on the user's desktop. Mutter renders
with EGL on the GPU render node, so WebGL and compositing are GPU-backed (unlike Xvfb with
llvmpipe). The X11 targets run against a rootful Xwayland (glamor) that is a Wayland client of
that shell, with no X window manager.

### Reproduce

```sh
pnpm install
pnpm --filter @forge/desktop exec playwright-core install webkit chromium
# Linux, no window on the desktop (needs gnome-shell, dbus-run-session, Xwayland, xauth, mcookie, gdbus):
pnpm --filter @forge/desktop bench -- --headless-compositor \
  --targets=electron-wayland,electron-x11,webkit-wayland,webkit-x11,chrome-wayland,chrome-x11
# macOS (targets default to electron,webkit):
pnpm --filter @forge/desktop bench
# Rebuild summary.md of an interrupted run from its JSON files:
pnpm --filter @forge/desktop bench -- --summarize=bench/results/<timestamp>
```

Results go to `apps/desktop/bench/results/<timestamp>/` (gitignored): one
`<target>-<renderer>.json` per combination and `summary.md`. Defaults: `--mb=32 --reps=3
--samples=1000 --window=1200x820`. Without `--headless-compositor` the window must stay visible:
mutter withholds frame callbacks from occluded windows, which stalls `requestAnimationFrame` (the
page fails after 5 s and the runner retries up to `--attempts` times).

**Electron OS sandbox on Ubuntu 23.10+.** AppArmor restricts unprivileged user namespaces, so an
unpackaged Electron aborts at startup unless its `chrome-sandbox` helper is setuid root. Either
fix the helper (`sudo chown root:root node_modules/electron/dist/chrome-sandbox && sudo chmod
4755 …`, path from `pnpm --filter @forge/desktop exec node -p "require('electron')"`) or opt in
to running without the OS sandbox for a throwaway bench run with `FORGE_BENCH_NO_SANDBOX=1`. The
runner never drops the sandbox on its own. The analysed run used `FORGE_BENCH_NO_SANDBOX=1`
(recorded as `osSandbox: "disabled-by-user"` in each Electron report).

**WebKit host libraries without sudo.** Playwright's MiniBrowser needs a few host libraries
that may be missing. On this host `ldd` on the bundled `libwebkitgtk-6.0.so` reported
`libavif.so.16`, `libevent-2.1.so.7` and `libgstcodecparsers-1.0.so.0` as not found
(`playwright-core install-deps webkit` installs them system-wide, with sudo). Without sudo:

```sh
mkdir -p ~/.local/share/forge-bench/webkit-libs && cd ~/.local/share/forge-bench/webkit-libs
apt-get download libavif16 libevent-2.1-7t64 libgstreamer-plugins-bad1.0-0
for d in *.deb; do dpkg-deb -x "$d" root; done
cat > wrapper.sh <<'EOF'
#!/bin/sh
here=$(dirname "$(readlink -f "$0")")
export LD_LIBRARY_PATH="$here/root/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec ~/.cache/ms-playwright/webkit-<build>/pw_run.sh "$@"
EOF
chmod +x wrapper.sh
FORGE_BENCH_WEBKIT_EXECUTABLE=$PWD/wrapper.sh pnpm --filter @forge/desktop bench -- ...
```

## Environment

From the report `harness`/`env` fields, except the CPU, OS, GPU model and Mesa version, which
come from the host (they are not in the JSON reports):

- Host: Ubuntu 24.04.4 LTS, Linux 6.17, x86_64, 13th Gen Intel Core i7-13620H.
- GPU (host): Intel Raptor Lake-P integrated graphics (PCI `8086:a7a8`), the only GPU in the
  machine; Mesa 25.2.8. WebGL in Electron/Chrome (reports):
  `ANGLE (Intel, Mesa Intel(R) Graphics (RPL-P), OpenGL ES 3.2)` on Wayland and `OpenGL 4.6` on
  X11. Electron reports `gpu_compositing: enabled`, `webgl: enabled`. WebKit masks the GPU
  string (`Apple GPU`), so the probe cannot confirm what it ran on.
- Display: headless GNOME Shell 46.0, virtual monitor 1920x1080 @ 60 Hz, device pixel ratio 1.
- Window 1200x820; all targets got a 128 x 42 terminal.

## Results

32 MB x 3 reps, 1000 latency samples, 10 000 lines scrollback. "Worst" columns take the worst of
the 3 throughput reps. Memory: Electron sums `app.getAppMetrics()` working sets; WebKit and
Chrome sum `ps` RSS of the browser process tree (Chrome's includes the whole browser). Treat
memory as indicative only.

| target | renderer | MB/s (median) | worst fps | worst janky frames | worst max gap ms | write→render p50 / p95 / p99 ms | write→next frame p50 / p95 / p99 ms | memory after MB (Δ during run) | JS heap MB |
|---|---|---|---|---|---|---|---|---|---|
| electron-wayland | webgl | 50.5 | 46.8 | 3 | 83 | 7.6 / 15.7 / 16.8 | 23.9 / 32.1 / 33.2 | 656 (+84) | 24.2 |
| electron-wayland | dom | 51.2 | 51.2 | 1 | 67 | 7.5 / 15.7 / 16.7 | 24.0 / 32.2 / 33.2 | 654 (+83) | 21.0 |
| electron-x11 | webgl | 47.1 | 48.8 | 3 | 84 | 13.4 / 21.1 / 22.4 | 30.0 / 37.9 / 38.9 | 575 (+85) | 23.5 |
| electron-x11 | dom | 52.0 | 50.0 | 2 | 58 | 13.7 / 21.1 / 22.8 | 30.3 / 38.0 / 39.3 | 569 (+78) | 21.0 |
| webkit-wayland | webgl | 33.2 | 34.0 | 5 | 70 | 1 / 2 / 3 | 14 / 18 / 23 | 752 (+362) | n/a |
| webkit-wayland | dom | 38.1 | 40.0 | 3 | 66 | 1 / 2 / 2 | 8 / 16 / 17 | 846 (+459) | n/a |
| webkit-x11 | webgl | 29.5 | 33.4 | 6 | 67 | 2 / 2 / 5 | 14 / 16 / 30 | 760 (+376) | n/a |
| webkit-x11 | dom | 43.2 | 40.5 | 3 | 67 | 1 / 2 / 2 | 8 / 16 / 17 | 844 (+465) | n/a |
| chrome-wayland | webgl | 50.6 | 44.3 | 3 | 100 | 7.9 / 15.8 / 16.8 | 24.3 / 32.2 / 33.3 | 1043 (+94) | 24.3 |
| chrome-wayland | dom | 49.9 | 49.7 | 3 | 67 | 7.6 / 15.7 / 16.7 | 24.1 / 32.2 / 33.2 | 1036 (+91) | 21.5 |
| chrome-x11 | webgl | 52.1 | 49.7 | 3 | 78 | 13.3 / 21.2 / 22.3 | 29.6 / 37.9 / 39.0 | 1007 (+95) | 24.7 |
| chrome-x11 | dom | — | — | — | — | — | — | — | — |

`chrome-x11 / dom` has no result: the runner writes `summary.md` only after the last
combination, and this run has neither a JSON file nor a summary, so it was stopped while that
last combination ran. It was not rerun because Chrome is only a control and the other eleven
combinations are complete. The summary was rebuilt with `--summarize`.

Per-repetition detail from the JSON files:

- Every target is slower on the first throughput rep (cold JIT): Electron 38.4–47.6 MB/s on
  rep 1, then 47.1–54.2. The single long task seen in the Chromium targets (69–85 ms) is in that
  first WebGL rep; reps 2 and 3 have none. WebKit does not expose long tasks.
- Throughput is parse-bound: in every rep, xterm's parse time is 96.8–99.9 % of the total time
  (e.g. Electron Wayland WebGL rep 2: 587.5 ms parse of 590.5 ms total), so WebGL and DOM land
  close together in the Chromium targets.
- WebKit WebGL drops more frames than WebKit DOM (estimated dropped 60 Hz frames per rep:
  42/12/1 Wayland and 41/32/19 X11 for WebGL, 14/3/0 and 13/0/0 for DOM). Electron drops 3–7
  frames in rep 1 and 0 afterwards.
- No WebGL context loss, no renderer fallback, no page errors and no latency timeouts in any
  report.
- Scrollback fill (10 000 lines): 179–253 ms in Electron, 259–382 ms in WebKit. JS heap after
  fill is 21.0–24.2 MB in Electron.
- A smaller smoke run on the same setup (`2026-12-07T16-27-59-955Z`, 2 MB, 50 samples, WebGL
  only) shows the same latency pattern (Electron Wayland write→render p95 15.8 ms, X11 21.0 ms).

## Against the performance budgets

| Budget | What this spike shows |
|---|---|
| Keystroke → glyph p95 < 16 ms | Not settled. Electron on Wayland: write→render p95 15.7 ms, write→next frame p95 32.1 ms; X11 (nested Xwayland): 21.1 / 37.9 ms. The write→render p95 is almost exactly the wait for the next 60 Hz vsync (0.95 x 16.7 ms), since xterm draws in the next animation frame; the renderer itself adds little. At 60 Hz any vsync-aligned renderer spends most of a 16 ms p95 budget waiting for the frame, before the compositor presents it. The budget needs a precise definition (end point and refresh rate) and a presentation-time measurement before Phase 2 enforces it. |
| `cat` of 100 MB does not freeze the UI | Plausible at the renderer level: at ~50 MB/s xterm needs about 2 s of parsing for 100 MB, and with watermark flow control Electron keeps producing frames (worst rep 46.8–51.2 fps, max gap 58–84 ms, all in the cold first rep). The daemon-side frame throttling planned for Phase 2 is still needed to keep parse work bounded. |
| Daemon RSS, UI cold start, 20 concurrent agents | Not measured by this spike. |

## Comparison

- **Electron vs WebKitGTK.** Electron is faster on throughput (47.1–52.0 vs 29.5–43.2 MB/s
  median) and frame pacing (worst fps 46.8–51.2 vs 33.4–40.5, fewer dropped frames). WebKit's
  very low write→render (1–2 ms) is not a like-for-like win: WebKit's `performance.now()` has
  1 ms resolution here (all its values are whole milliseconds), and a write→render far below one
  frame means WebKitGTK ran xterm's animation frame callback without waiting for the next vsync;
  its write→next frame p95 (16–18 ms) is lower than Chromium's, but Chromium's number
  includes a whole extra frame by construction (see Method). Memory growth during the run is
  larger in WebKit (+362 to +465 MB vs +78 to +85 MB), with the caveat that the methods differ.
- **Electron vs Chrome.** Within noise on every metric (e.g. Wayland WebGL 50.5 vs 50.6 MB/s,
  write→render p95 15.7 vs 15.8 ms), with Chrome running with its OS sandbox and Electron
  without it (its GPU info also reports `inProcessGpu: true`). Electron adds no measurable
  renderer overhead, and the missing sandbox in the Electron runs did not visibly change the
  results.
- **Wayland vs X11.** Throughput is the same; latency is higher on X11 for both Electron and
  Chrome, by 5.4–6.2 ms at p50 and 5.4 ms at p95. X11 here is a rootful Xwayland nested in
  headless mutter with no window manager, which is not a native Xorg session; this gap should
  not be attributed to Electron or to X11 in general.
- **WebGL vs DOM.** No throughput or latency advantage for WebGL at 1200x820, DPR 1, on this
  iGPU; DOM is slightly better on frame pacing in the cold rep. In WebKit, WebGL is worse than
  DOM. The WebGL renderer's expected benefit (less main-thread layout at large viewports and on
  HiDPI) is not exercised by this configuration.

## Caveats

- WebKitGTK ran as Playwright's GTK4 MiniBrowser (`libwebkitgtk-6.0`), not Tauri's
  `webkit2gtk-4.1` (GTK3) as distributions ship it. Version, build options and GPU process
  setup differ; the WebKit rows are a proxy.
- No macOS data yet. On macOS Tauri would use WKWebView (system WebKit), whose behaviour is not
  represented by WebKitGTK.
- One GPU vendor (Intel iGPU, Mesa). No AMD or NVIDIA data, no proprietary NVIDIA driver.
- Headless GNOME Shell on a 60 Hz virtual monitor, not a physical display; no KDE/wlroots
  compositors, no native Xorg, no HiDPI or high-refresh displays.
- Frame statistics assume 60 Hz; on 120 Hz displays janky/dropped counts are not comparable.
- One run per combination (three throughput reps each); no cross-run variance analysis beyond
  the smoke run.
- Latency stops at the renderer (see Method); input handling and the daemon round trip are not
  included.

## Recommendation

**Confirm D-003 (Electron) for Linux.** On the same hardware Electron outperforms the WebKitGTK
proxy on throughput and frame pacing, matches stock Chrome, and the WebGL addon ran without
context loss or fallback on both Wayland and X11. Nothing measured favours a WebKit-based shell
on Linux. Keep Tauri as the documented fallback until the macOS run is in; flip D-003 from
provisional to final only if macOS shows no regression.

Follow-ups:

1. Run the bench on macOS (Apple Silicon, ideally also Intel) with the default targets
   (`electron`, `webkit`).
2. Define the keystroke-latency budget precisely (end point: frame commit or presentation;
   refresh rate) and add a presentation-time measurement before Phase 2 enforces it.
3. Repeat on an NVIDIA (proprietary driver) and an AMD machine, and on a native X11 session.
4. Repeat at a large/HiDPI window to check whether the WebGL renderer pays off there; keep the
   DOM renderer as the automatic fallback on WebGL context loss either way.
