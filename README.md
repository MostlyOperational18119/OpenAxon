# OpenAxon

An open-source replacement for the Windows-only *Axon Servo Programming Software*.

* **macOS**: native AppKit app (run `openaxon` with no arguments), plus the CLI
* **Linux**: command-line tool
* Works with the stock Axon USB programming adapter (`0471:13aa`)

It can read and write all servo settings, save and load `.svo` files, restore
factory defaults, and flash `.sfw` firmware (used to switch servo modes).
The protocol was reverse-engineered from the official v1.0.5 software; see
[docs/PROTOCOL.md](docs/PROTOCOL.md).

## Download

Prebuilt binaries are on the [Releases](https://github.com/MostlyOperational18119/openaxon/releases) page:

| File | Contents |
|------|----------|
| `OpenAxon-…-macos.zip` | macOS app (Apple Silicon + Intel) |
| `openaxon-…-macos-universal.tar.gz` | macOS command-line tool |
| `openaxon-…-linux-x86_64.tar.gz`, `…-linux-aarch64.tar.gz` | Linux command-line tool (static, runs on any distro) + udev rule |
| `openaxon-…-windows-x86_64.zip` | Windows command-line tool (Intel/AMD) |
| `openaxon-…-windows-arm64.zip` | Windows command-line tool (ARM, e.g. Snapdragon X) |

The macOS app isn't notarized, so the first time you open it, macOS will say it
can't verify the developer. Right-click the app and choose **Open**, or run
`xattr -dr com.apple.quarantine OpenAxon.app`.

## Releasing

Bump `version` in `Cargo.toml`, commit, then tag and push:

```sh
git tag v0.1.0 && git push origin v0.1.0
```

The [release workflow](.github/workflows/release.yml) builds every platform,
runs the tests, and publishes a GitHub release with the files above and
`SHA256SUMS.txt`. The tag must match the `Cargo.toml` version. To build without
publishing, run the workflow manually from the Actions tab; the builds are
attached to that run as artifacts.

## Build

```sh
cargo build --release        # → target/release/openaxon
scripts/bundle-macos.sh target/release/openaxon .   # macOS: → ./OpenAxon.app
```

No C libraries are needed on Linux; the pure-Rust hidraw backend is used. To let
non-root users access the adapter, install the udev rule:

```sh
sudo cp udev/99-axon-programmer.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

## Use

```sh
openaxon                      # macOS: open the GUI
openaxon info                 # adapter, servo and current settings
openaxon read -o backup.svo   # save settings to a file
openaxon write backup.svo     # apply settings from a file
openaxon set --range 255 --inverted true --signal 500-2500
openaxon set --overload-protection true --overload-level 1:60:5
openaxon reset                # factory defaults
openaxon flash Axon_MAX_CR.sfw
openaxon show backup.svo      # inspect a file, no device needed
openaxon --trace info         # print raw USB packets (debugging)
```

`set` changes only the options you pass. Everything else, including bytes we
don't understand, is written back exactly as the servo reported it.

`OPENAXON_DEMO=1 openaxon` opens the GUI with a sample servo loaded, so you can
look at the interface without the hardware.

## Status

The protocol and file formats were recovered from the original binary and are
covered by unit tests. **This has not yet been tested against real hardware.**
Before writing to a servo, run `openaxon --trace info` to check that the adapter responds as expected, and keep a
backup with `openaxon read -o backup.svo`. Firmware flashing should be your last test.
