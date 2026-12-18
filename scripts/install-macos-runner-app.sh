#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROLE=""
SERVER_URL="${CAOS_SERVER_URL:-http://127.0.0.1:19090}"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-Developer ID Application: DAVID ORAGINSKY BLOOHIN (Z7589R323Y)}"
IPHONE_WORKER1_OID="${CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED:-}"
SKIP_LAUNCHCTL=0

while [ $# -gt 0 ]; do
  case "$1" in
    --role)
      ROLE="${2:-}"
      shift 2
      ;;
    --role=*)
      ROLE="${1#*=}"
      shift
      ;;
    --server-url)
      SERVER_URL="${2:-}"
      shift 2
      ;;
    --identity)
      CODESIGN_IDENTITY="${2:-}"
      shift 2
      ;;
    --iphone-paired-worker1-oid)
      IPHONE_WORKER1_OID="${2:-}"
      shift 2
      ;;
    --iphone-paired-worker1-oid=*)
      IPHONE_WORKER1_OID="${1#*=}"
      shift
      ;;
    --skip-launchctl)
      SKIP_LAUNCHCTL=1
      shift
      ;;
    *)
      echo "usage: $0 --role <mini|macbook> [--iphone-paired-worker1-oid <40-hex>] [--server-url <url>] [--identity <codesign-id>] [--skip-launchctl]" >&2
      exit 2
      ;;
  esac
done

case "$ROLE" in
  mini|mac-mini)
    ROLE="mini"
    ;;
  macbook|laptop)
    ROLE="macbook"
    ;;
  *)
    echo "error: --role must be 'mini' or 'macbook' (got '${ROLE}')" >&2
    exit 2
    ;;
esac

SUPPORT_DIR="$HOME/Library/Application Support/caos-runnerd"
TOKEN_FILE="$SUPPORT_DIR/runner-token"
LEGACY_WRAPPER="$SUPPORT_DIR/bin/run-caos-runnerd.sh"
PLIST_PATH="$HOME/Library/LaunchAgents/com.athena.caos-runnerd.plist"
APP_PARENT="$HOME/Applications"
APP_DEST="$APP_PARENT/CAOS Runner.app"
ENTITLEMENTS="$REPO_ROOT/integrations/macos/CAOSRunner.entitlements"

mkdir -p "$SUPPORT_DIR" "$APP_PARENT" "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
chmod 700 "$SUPPORT_DIR"

# Migrate CAOS_RUNNER_TOKEN from legacy run-caos-runnerd.sh if runner-token does not exist yet.
if [ ! -s "$TOKEN_FILE" ] && [ -f "$LEGACY_WRAPPER" ]; then
  /usr/bin/python3 - "$LEGACY_WRAPPER" "$TOKEN_FILE" <<'PY'
import os, pathlib, re, sys
wrapper = pathlib.Path(sys.argv[1]).read_text()
dst = pathlib.Path(sys.argv[2])
m = re.search(r'^export\s+CAOS_RUNNER_TOKEN=["\']?([^"\'\r\n]+)["\']?\s*$', wrapper, re.M)
if m and m.group(1).strip():
    fd = os.open(str(dst), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(m.group(1).strip() + "\n")
    os.chmod(dst, 0o600)
PY
fi

if [ ! -s "$TOKEN_FILE" ]; then
  echo "error: missing non-empty 0600 runner token at $TOKEN_FILE" >&2
  exit 1
fi
chmod 600 "$TOKEN_FILE"

if [ "$ROLE" = "macbook" ]; then
  MACBOOK_HMAC_FILE="$SUPPORT_DIR/macbook-hmac-key"
  IPHONE_HMAC_FILE="$SUPPORT_DIR/iphone-paired-hmac-key"
  for kf in "$MACBOOK_HMAC_FILE" "$IPHONE_HMAC_FILE"; do
    if [ ! -s "$kf" ]; then
      echo "error: --role macbook requires 0600 HMAC key file at $kf (>= 32 bytes)" >&2
      exit 1
    fi
    chmod 600 "$kf"
  done
  if [ -z "$IPHONE_WORKER1_OID" ] && [ -f "$PLIST_PATH" ]; then
    IPHONE_WORKER1_OID="$(/usr/bin/python3 - "$PLIST_PATH" <<'PY'
import plistlib, sys
with open(sys.argv[1], "rb") as f:
    pl = plistlib.load(f)
print((pl.get("EnvironmentVariables") or {}).get("CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED", "").strip())
PY
)"
  fi
  if ! printf '%s' "$IPHONE_WORKER1_OID" | grep -Eq '^[0-9a-fA-F]{40}$'; then
    echo "error: --role macbook requires --iphone-paired-worker1-oid <40-hex-sha1>" >&2
    exit 1
  fi
  IPHONE_WORKER1_OID="$(printf '%s' "$IPHONE_WORKER1_OID" | tr 'A-F' 'a-f')"
fi

echo "==> Building native macOS CAOS binaries (runnerd, caos, worker-runner)..."
cargo build --manifest-path "$REPO_ROOT/rust/Cargo.toml" --release --locked \
  -p caos --bin caos \
  -p runnerd --bin runnerd \
  -p worker-runner --bin worker-runner

STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/caos-runner-app.XXXXXX")"
trap 'rm -rf "$STAGE_ROOT"' EXIT
STAGE_APP="$STAGE_ROOT/CAOS Runner.app"
mkdir -p "$STAGE_APP/Contents/MacOS" "$STAGE_APP/Contents/Helpers"

echo "==> Compiling native Swift Accessibility helper (caos-ax)..."
swiftc -O "$REPO_ROOT/tools/macos-ax/caos-ax.swift" -o "$STAGE_APP/Contents/Helpers/caos-ax"

install -m 0755 "$REPO_ROOT/rust/target/release/runnerd" "$STAGE_APP/Contents/MacOS/CAOSRunner"
install -m 0755 "$REPO_ROOT/rust/target/release/caos" "$STAGE_APP/Contents/Helpers/caos"
install -m 0755 "$REPO_ROOT/rust/target/release/worker-runner" "$STAGE_APP/Contents/Helpers/caos-worker-runner"

# Also refresh ~/.local/bin convenience copies if ~/.local/bin exists.
if [ -d "$HOME/.local/bin" ]; then
  install -m 0755 "$STAGE_APP/Contents/Helpers/caos-ax" "$HOME/.local/bin/caos-ax"
fi

cat > "$STAGE_APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>CAOS Runner</string>
  <key>CFBundleExecutable</key>
  <string>CAOSRunner</string>
  <key>CFBundleIdentifier</key>
  <string>com.athena.caos-runner</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>CAOS Runner</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSAppleEventsUsageDescription</key>
  <string>CAOS Runner automates macOS apps and browsers on behalf of Athena.</string>
</dict>
</plist>
PLIST

xattr -cr "$STAGE_APP"

sign_with_timestamp_fallback() {
  if ! codesign "$@" --timestamp 2>/dev/null; then
    codesign "$@" --timestamp=none
  fi
}

echo "==> Signing CAOS Runner.app inside-out with '$CODESIGN_IDENTITY'..."
for helper in caos caos-worker-runner caos-ax; do
  sign_with_timestamp_fallback \
    --force \
    --options runtime \
    --entitlements "$ENTITLEMENTS" \
    --identifier "com.athena.caos-runner.${helper}" \
    --sign "$CODESIGN_IDENTITY" \
    "$STAGE_APP/Contents/Helpers/$helper"
done

sign_with_timestamp_fallback \
  --force \
  --options runtime \
  --entitlements "$ENTITLEMENTS" \
  --sign "$CODESIGN_IDENTITY" \
  "$STAGE_APP"

codesign --verify --deep --strict --verbose=2 "$STAGE_APP"

GUI_DOMAIN="gui/$(id -u)"
if [ "$SKIP_LAUNCHCTL" -eq 0 ]; then
  launchctl bootout "$GUI_DOMAIN/com.athena.caos-runnerd" 2>/dev/null || true
fi

rm -rf "${APP_DEST}.prev"
if [ -d "$APP_DEST" ]; then
  mv "$APP_DEST" "${APP_DEST}.prev"
fi
mv "$STAGE_APP" "$APP_DEST"
rm -rf "${APP_DEST}.prev"
rm -f "$LEGACY_WRAPPER"

/usr/bin/python3 - "$ROLE" "$PLIST_PATH" "$APP_DEST" "$SERVER_URL" "$TOKEN_FILE" "$IPHONE_WORKER1_OID" <<'PY'
import os, pathlib, plistlib, pwd, sys

role, plist_path, app_dest, server_url, token_file, iphone_oid = sys.argv[1:7]
home = str(pathlib.Path.home())
user = pwd.getpwuid(os.getuid()).pw_name
support_dir = f"{home}/Library/Application Support/caos-runnerd"

existing_env = {}
p = pathlib.Path(plist_path)
if p.exists():
    try:
        with p.open("rb") as f:
            existing_env = (plistlib.load(f).get("EnvironmentVariables") or {})
    except Exception:
        existing_env = {}

default_iphone_preflight = (
    "xcrun devicectl list devices --quiet --timeout 10 --json-output - | "
    "/usr/bin/python3 -c 'import json,sys; d=json.load(sys.stdin); "
    "sys.exit(0 if any(x.get(\"hardwareProperties\",{}).get(\"reality\")==\"physical\" "
    "and x.get(\"hardwareProperties\",{}).get(\"deviceType\")==\"iPhone\" "
    "and x.get(\"connectionProperties\",{}).get(\"pairingState\")==\"paired\" "
    "and (x.get(\"connectionProperties\",{}).get(\"transportType\")==\"wired\" "
    "or x.get(\"connectionProperties\",{}).get(\"tunnelState\") in (\"connected\",\"connecting\")) "
    "for x in d.get(\"result\",{}).get(\"devices\",[])) else 1)'"
)

env = {
    "HOME": home,
    "USER": user,
    "LOGNAME": user,
    "CAOS_RUNNER_BACKEND": "macos",
    "CAOS_SERVER_URL": server_url,
    "CAOS_RUNNER_TOKEN_FILE": token_file,
    "HERMES_GH_INSTALLATION_REQUIRED": "1",
    "GIT_CONFIG_COUNT": "3",
    "GIT_CONFIG_KEY_0": "credential.useHttpPath",
    "GIT_CONFIG_VALUE_0": "true",
    "GIT_CONFIG_KEY_1": "credential.https://github.com.helper",
    "GIT_CONFIG_VALUE_1": "",
    "GIT_CONFIG_KEY_2": "credential.https://github.com.helper",
    "GIT_CONFIG_VALUE_2": f"!/usr/bin/env HOME={home} /usr/bin/python3 {home}/.hermes/bin/gh-installation.py --git-credential {home}/.local/bin/token-broker /opt/homebrew/bin/gh",
    "CAOS_MACOS_PASSTHROUGH_ENV": "HERMES_GH_INSTALLATION_REQUIRED,GIT_CONFIG_COUNT,GIT_CONFIG_KEY_0,GIT_CONFIG_VALUE_0,GIT_CONFIG_KEY_1,GIT_CONFIG_VALUE_1,GIT_CONFIG_KEY_2,GIT_CONFIG_VALUE_2",
}

if role == "mini":
    env["CAOS_HOST_PROFILES"] = "host://darwin-arm64/xcode=4,host://darwin-arm64/macos=4,host://darwin-arm64/gui=1:preserve_home"
    env["CAOS_MACOS_PREFLIGHT_CMD_GUI"] = existing_env.get(
        "CAOS_MACOS_PREFLIGHT_CMD_GUI",
        'launchctl print "gui/$(id -u)" >/dev/null 2>&1',
    )
else:
    env["CAOS_HOST_PROFILES"] = "host://darwin-arm64/iphone-paired=1:preserve_home,host://darwin-arm64/macbook=1:preserve_home"
    env["CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED"] = existing_env.get(
        "CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED",
        default_iphone_preflight,
    )
    env["CAOS_MACOS_HMAC_KEY_FILE_MACBOOK"] = f"{support_dir}/macbook-hmac-key"
    env["CAOS_MACOS_HMAC_KEY_FILE_IPHONE_PAIRED"] = f"{support_dir}/iphone-paired-hmac-key"
    env["CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED"] = iphone_oid

plist_obj = {
    "Label": "com.athena.caos-runnerd",
    "AssociatedBundleIdentifiers": ["com.athena.caos-runner"],
    "ProcessType": "Interactive",
    "LimitLoadToSessionType": ["Aqua"],
    "ProgramArguments": [
        f"{app_dest}/Contents/MacOS/CAOSRunner",
        "--backend=macos",
    ],
    "EnvironmentVariables": env,
    "RunAtLoad": True,
    "KeepAlive": True,
    "ThrottleInterval": 5,
    "ExitTimeOut": 15,
    "StandardOutPath": f"{home}/Library/Logs/caos-runnerd.out.log",
    "StandardErrorPath": f"{home}/Library/Logs/caos-runnerd.err.log",
}

tmp = p.with_suffix(".plist.tmp")
with tmp.open("wb") as f:
    plistlib.dump(plist_obj, f, sort_keys=True)
os.chmod(tmp, 0o644)
os.replace(tmp, p)
PY

if [ "$SKIP_LAUNCHCTL" -eq 0 ]; then
  launchctl bootstrap "$GUI_DOMAIN" "$PLIST_PATH"
  launchctl kickstart -k "$GUI_DOMAIN/com.athena.caos-runnerd" 2>/dev/null || true
fi

echo "==> Installed signed $APP_DEST (--role $ROLE)"
codesign -dv --verbose=2 "$APP_DEST" 2>&1 | grep -E '^(Executable|Identifier|TeamIdentifier|Authority|Runtime Version)' || true
