# Native macOS CAOS Runner (`CAOS Runner.app`)

Signed Apple Silicon `.app` bundle (`~/Applications/CAOS Runner.app`,
`CFBundleIdentifier = com.athena.caos-runner`) and LaunchAgent installer for
running `CAOSRunner --backend=macos` directly inside the logged-in user's
`Aqua` GUI session — without an intermediate `/bin/bash` wrapper — so macOS TCC
(`Accessibility`, `Automation`, `Screen Recording`) permanently remembers grants
across rebuilds via Apple's Developer ID designated requirement.

`scripts/install-macos-runner-app.sh` is the single source of truth for
generating `~/Library/LaunchAgents/com.athena.caos-runnerd.plist` locally or on
a remote Mac over SSH (`--remote <ssh-host>`).

## Profiles

- **Mac Mini (`--role mini`):**
  `host://darwin-arm64/xcode=6,host://darwin-arm64/gui=1:preserve_home`
  (6 unified warm-cached Xcode/Simulator/SwiftPM slots + 1 serialized Aqua GUI slot)
- **MacBook Pro (`--role macbook`):**
  `host://darwin-arm64/iphone-paired=1:preserve_home,host://darwin-arm64/macbook=1:preserve_home`
  with per-profile HMAC-SHA256 + single-use replay protection
  (`CAOS_MACOS_HMAC_KEY_FILE_MACBOOK`, `CAOS_MACOS_HMAC_KEY_FILE_IPHONE_PAIRED`,
  `CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED`) and
  `CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED` gating paired-device polls (wired USB
  or established CoreDevice `connected` tunnel, with 15s failed-preflight backoff).

## Bundle Contents & Helpers

- `Contents/MacOS/CAOSRunner` (`runnerd --backend=macos`, reads `0600` `CAOS_RUNNER_TOKEN_FILE`)
- `Contents/Helpers/caos` (`caos runner`)
- `Contents/Helpers/caos-worker-runner` (`worker-runner`)
- `Contents/Helpers/caos-ax` (native Swift Accessibility & browser helper CLI:
  `status [--prompt]`, `open-url`, `windows`, `move-window`, `tree`, `press` —
  automatically first on child `PATH`)

## Installation

```sh
# Build & sign once on MacBook Pro and deploy remotely to Mac Mini:
./scripts/install-macos-runner-app.sh --role mini --remote mini

# Or install locally on MacBook Pro (preserves existing worker1 OID & iPhone UDID):
./scripts/install-macos-runner-app.sh --role macbook
```

Grant **Accessibility**, **Automation**, and **Screen Recording** once to
**`CAOS Runner`** in System Settings -> Privacy & Security (`caos-ax status --prompt`
surfaces the native Accessibility prompt).
