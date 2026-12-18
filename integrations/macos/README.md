# Native macOS CAOS Runner (`caos-runnerd --backend=macos`)

LaunchAgent plist templates for native macOS hosts running `caos-runnerd` in the
logged-in user's `Aqua` GUI session:

- `com.athena.caos-runnerd.athena-mac-mini.plist`:
  `host://darwin-arm64/xcode=2,host://darwin-arm64/macos=2,host://darwin-arm64/gui=1:preserve_home`
- `com.athena.caos-runnerd.athena-macbook.plist`:
  `host://darwin-arm64/iphone-paired=1:preserve_home,host://darwin-arm64/gui=1:preserve_home`
  with `CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED` gating polls until a paired
  physical iPhone is reachable via `xcrun devicectl`.

## Installation

1. Build native macOS binaries (`caos`, `caos-runnerd`, `caos-worker-runner`):
   ```sh
   cargo build --manifest-path rust/Cargo.toml --release -p caos --bin caos -p runnerd --bin runnerd -p worker-runner --bin worker-runner
   install -m 0755 rust/target/release/caos ~/.local/bin/caos
   install -m 0755 rust/target/release/runnerd ~/.local/bin/caos-runnerd
   install -m 0755 rust/target/release/worker-runner ~/.local/bin/caos-worker-runner
   ```
2. Copy the host's template to `~/Library/LaunchAgents/com.athena.caos-runnerd.plist`
   and substitute `__HOME__`, `__CAOS_SERVER_TAILSCALE_IP__`,
   `__CAOS_SERVER_PORT__`, and `__CAOS_RUNNER_TOKEN__` (remove `CAOS_RUNNER_TOKEN`
   if the server has token auth disabled).
3. Load into the user's `Aqua` GUI session (never a headless `LaunchDaemon`):
   ```sh
   launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.athena.caos-runnerd.plist
   ```
4. For `gui` / `iphone-paired`, grant **Screen Recording**, **Accessibility**,
   and **Automation** in System Settings -> Privacy & Security once to the
   signed `caos-runnerd` binary.
5. Job isolation & Xcode/Simulator jobs: each run sets `CAOS_DERIVED_DATA`
   (pass `-derivedDataPath "$CAOS_DERIVED_DATA"` to `xcodebuild`) and
   `CAOS_SIM_SET` (pass `--set "$CAOS_SIM_SET"` to `xcrun simctl`); any
   simulators created inside `$CAOS_SIM_SET` are shut down cleanly on job exit
   or interruption.
