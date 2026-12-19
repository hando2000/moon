# Moon memory benchmark tooling

Moon memory and startup measurements have not been published yet. Use the scripts below to measure Moon locally on your machine. Moon has a single default mode (no runtime profiles), so each script compares Moon with other editors on the same workload.

## Linux

The [Linux benchmark runner](../script/memory-benchmark-linux.py) uses `--moon` to measure Moon builds. It requires Python 3.11+, Xvfb, `xauth`, `dbus-run-session`, `xdotool`, `xwininfo`, `xclip`, ImageMagick, and a working Vulkan driver.

```sh
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- \
  script/memory-benchmark-linux.py --moon /path/to/moon --editors Moon Zed --scenario idle
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- \
  script/memory-benchmark-linux.py --moon /path/to/moon --editors Moon Zed --scenario workspace
```

To measure a remote server without the debug adapter store, set `MOON_REMOTE_PROFILE=headless-minimal` in the server process environment.

## macOS

`script/memory-benchmark` launches Moon and Zed with an isolated `--user-data-dir`, waits for them to settle, and sums `footprint(1)` over each process tree:

```sh
RUNS=5 SETTLE_SECONDS=20 script/memory-benchmark
```

On a macOS toolchain configured to use LLD, warm the release build and measure the next link with:

```sh
cargo rustc -p moon --release --bin moon --features gpui_platform/runtime_shaders -- -C link-arg=-Wl,--time-trace=/tmp/moon-link.json
```

Moon logs `the <profile> profile's plugins were active <n> ms after launch` once every plugin has activated (`<profile>` is always the single default mode) (`apps/desktop/src/main.rs`).
