# Moon memory benchmark tooling

Moon profile memory and startup measurements have not been published yet. Use the scripts below to measure Moon locally on your machine.

## Comparing profiles on Linux

The [Linux benchmark runner](../script/memory-benchmark-linux.py) uses `--moon` to measure Moon builds. It requires Python 3.11+, Xvfb, `xauth`, `dbus-run-session`, `xdotool`, `xwininfo`, `xclip`, ImageMagick, and a working Vulkan driver.

```sh
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- \
  script/memory-benchmark-linux.py --moon /path/to/moon --profiles standard minimal --scenario idle
xvfb-run -a -s '-screen 0 1280x800x24' dbus-run-session -- \
  script/memory-benchmark-linux.py --moon /path/to/moon --profiles standard minimal --scenario workspace
```

Desktop `minimal` omits the debug adapter store. To measure a remote server without that store, set `MOON_REMOTE_PROFILE=headless-minimal` in the server process environment.

## Comparing profiles on macOS

Use `script/memory-benchmark` with `--profiles` to launch each profile with an isolated `--user-data-dir`, wait for settle, and sum `footprint(1)` over the process tree:

```sh
RUNS=5 SETTLE_SECONDS=20 PROFILES="standard minimal creator" script/memory-benchmark --profiles
```

On a macOS toolchain configured to use LLD, warm the release build and measure the next link with:

```sh
cargo rustc -p moon --release --bin moon --features gpui_platform/runtime_shaders -- -C link-arg=-Wl,--time-trace=/tmp/moon-link.json
```

Moon logs `the <profile> profile's plugins were active <n> ms after launch` once every plugin of the profile has activated (`apps/desktop/src/main.rs`).
