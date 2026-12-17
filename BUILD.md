# Building Herdr Web

Herdr Web is an unofficial, source-only fork of [Herdr](https://github.com/herdrdev/herdr-app), not affiliated with or endorsed by the Herdr project. It publishes no binaries. This build path supports macOS on Apple Silicon only; other platforms are untested.

## Requirements

- Xcode Command Line Tools (`xcode-select --install`).
- Rust 1.95.0 (`rustup toolchain install 1.95.0`).
- Zig 0.16.0 for aarch64 macOS, unpacked at `../.toolchains/zig-aarch64-macos-0.16.0/` relative to the checkout. Verify the download against Zig's published checksum.
- Bun 1.4.4 (the CI version) or newer for the script tests; older Bun versions cannot read the lockfile. Node.js is needed for tools that use it.
- A compatible installed [herdr-core](https://github.com/herdrdev/herdr-core) (`hc`).

Initialize the vendored Ghostty submodule:

```sh
git submodule update --init --recursive
```

## Build without installing

From a clean checkout:

```sh
scripts/web-build-app.sh --build-only
```

The script uses `cargo +1.95.0 build --release --locked --features web-build`, with two jobs by default (`CARGO_BUILD_JOBS` overrides it). It creates and ad-hoc signs `target/web-app/Herdr Web.app`, verifies its signature and version, then stops. It does not install, register, launch or quit an app. The bundle includes LICENSE, NOTICE and THIRD-PARTY-NOTICES.

The `web-build` feature is always enabled by the script. It disables telemetry collection and transmission, feedback and app/core updates even if `HERDR_APP_RELEASE`, `HERDR_RELEASES_URL`, `HERDR_TELEMETRY_URL` or `HERDR_FEEDBACK_URL` are set. This build never auto-updates; update your source and rebuild instead.

## Optional local installation

With Herdr Web quit, `scripts/web-build-app.sh` without arguments builds and installs to `~/Applications/Herdr Web.app`; it retains the previous bundle in `target/web-app/previous.app`. `--verify` checks that installed bundle only. `HERDR_WEB_APP` overrides the install destination. No official Herdr binary or CLI link is replaced.

The bundle is ad-hoc signed, not notarized. macOS may require right-click **Open** for a locally built app.

Herdr Web shares `~/.config/herdr-app` with official Herdr. Run only one at a time. Native web views require `"native_views": true` in that app home's settings.json. Back up your app home before trying your own build; it contains installed mods and saved state. The name, icon and bundle identifier (`dev.herdr.app.web`) are retained; this is not an official distribution.

## Tests in your fork

```sh
export ZIG="$PWD/../.toolchains/zig-aarch64-macos-0.16.0/zig"
export PATH="$(dirname "$ZIG"):$PATH"
RUSTUP_TOOLCHAIN=1.95.0 just check
HERDR_APP_RELEASE=1 HERDR_RELEASES_URL=http://127.0.0.1:9 \
  HERDR_TELEMETRY_URL=http://127.0.0.1:9 HERDR_FEEDBACK_URL=http://127.0.0.1:9 \
  cargo +1.95.0 test --locked -p herdr-app --features web-build web_build_disables_endpoints -j 2
```

The endpoint tests exercise the web-build guards with release compilation and runtime endpoint overrides. `just check` also runs the third-party notices test. If Cargo inputs change, regenerate THIRD-PARTY-NOTICES with `just notices` (requires cargo-about 0.9.3; see licenses/README.md).

This fork doesn't accept issues or pull requests. Forks for your own use are welcome under Apache-2.0.
