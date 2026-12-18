# Native macOS CAOS Runner (`CAOS Runner.app`)

Signed Apple Silicon `.app` bundle (`~/Applications/CAOS Runner.app`,
`CFBundleIdentifier = com.athena.caos-runner`) and LaunchAgent templates for
running `CAOSRunner --backend=macos` directly inside the logged-in user's
`Aqua` GUI session — without an intermediate `/bin/bash` wrapper — so macOS TCC
(`Accessibility`, `Automation`, `Screen Recording`) permanently remembers grants
across rebuilds via Apple's Developer ID designated requirement.

## Profiles

- **Mac Mini (`--role mini`, `com.athena.caos-runnerd.athena-mac-mini.plist`):**
  `host://darwin-arm64/xcode=4,host://darwin-arm64/macos=4,host://darwin-arm64/gui=1:preserve_home`
- **MacBook Pro (`--role macbook`, `com.athena.caos-runnerd.athena-macbook.plist`):**
  `host://darwin-arm64/iphone-paired=1:preserve_home,host://darwin-arm64/macbook=1:preserve_home`
  with per-profile HMAC-SHA256 + single-use replay protection
  (`CAOS_MACOS_HMAC_KEY_FILE_MACBOOK`, `CAOS_MACOS_HMAC_KEY_FILE_IPHONE_PAIRED`,
  `CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED`) and
  `CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED` gating paired-device polls.

## Bundle Contents & Helpers

- `Contents/MacOS/CAOSRunner` (`runnerd --backend=macos`, reads `0600` `CAOS_RUNNER_TOKEN_FILE`)
- `Contents/Helpers/caos` (`caos runner`)
- `Contents/Helpers/caos-worker-runner` (`worker-runner`)
- `Contents/Helpers/caos-ax` (native Swift Accessibility & browser helper CLI:
  `status [--prompt]`, `open-url`, `windows`, `move-window`, `tree`, `press` —
  automatically first on child `PATH`)

## Installation

```sh
# Mac Mini
./scripts/install-macos-runner-app.sh --role mini

# MacBook Pro (after provisioning 0600 macbook-hmac-key and iphone-paired-hmac-key)
./scripts/install-macos-runner-app.sh --role macbook --iphone-paired-worker1-oid <40-hex-sha1>
```

Grant **Accessibility**, **Automation**, and **Screen Recording** once to
**`CAOS Runner`** in System Settings -> Privacy & Security (`caos-ax status --prompt`
surfaces the native Accessibility prompt).
