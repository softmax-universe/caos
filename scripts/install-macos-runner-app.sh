#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROLE=""
REMOTE_HOST=""
SERVER_URL="${CAOS_SERVER_URL:-http://127.0.0.1:19090}"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
IPHONE_WORKER1_OID="${CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED:-}"
IPHONE_UDID="${CAOS_MACOS_IPHONE_UDID:-}"
OVERRIDE_IPHONE_PREFLIGHT="${CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED:-}"
SKIP_LAUNCHCTL=0

while [ $# -gt 0 ]; do
  case "$1" in
    --role) ROLE="${2:-}"; shift 2 ;;
    --role=*) ROLE="${1#*=}"; shift ;;
    --remote) REMOTE_HOST="${2:-}"; shift 2 ;;
    --remote=*) REMOTE_HOST="${1#*=}"; shift ;;
    --server-url) SERVER_URL="${2:-}"; shift 2 ;;
    --identity) CODESIGN_IDENTITY="${2:-}"; shift 2 ;;
    --iphone-paired-worker1-oid) IPHONE_WORKER1_OID="${2:-}"; shift 2 ;;
    --iphone-paired-worker1-oid=*) IPHONE_WORKER1_OID="${1#*=}"; shift ;;
    --iphone-udid) IPHONE_UDID="${2:-}"; shift 2 ;;
    --iphone-udid=*) IPHONE_UDID="${1#*=}"; shift ;;
    --skip-launchctl) SKIP_LAUNCHCTL=1; shift ;;
    *)
      echo "usage: $0 --role <mini|macbook> [--remote <ssh-host>] [--iphone-paired-worker1-oid <40-hex>] [--iphone-udid <udid>] [--server-url <url>] [--identity <codesign-id>] [--skip-launchctl]" >&2
      exit 2
      ;;
  esac
done

case "$ROLE" in
  mini|mac-mini) ROLE="mini" ;;
  macbook|laptop) ROLE="macbook" ;;
  *)
    echo "error: --role must be 'mini' or 'macbook' (got '${ROLE}')" >&2
    exit 2
    ;;
esac

if [ -z "$CODESIGN_IDENTITY" ]; then
  CODESIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application:[^"]*\)".*/\1/p' | head -n 1 || true)"
  if [ -z "$CODESIGN_IDENTITY" ]; then
    CODESIGN_IDENTITY="-"
  fi
fi

ENTITLEMENTS="$REPO_ROOT/integrations/macos/CAOSRunner.entitlements"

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
  <string>com.softmax.caos.runner.macos</string>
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
  <string>CAOS Runner automates macOS apps and browsers for Softmax CAOS.</string>
</dict>
</plist>
PLIST

xattr -cr "$STAGE_APP"

sign_target() {
  if [ "$CODESIGN_IDENTITY" = "-" ]; then
    codesign --force --sign - "$@"
  elif ! codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign "$CODESIGN_IDENTITY" "$@" --timestamp 2>/dev/null; then
    codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign "$CODESIGN_IDENTITY" "$@" --timestamp=none
  fi
}

echo "==> Signing CAOS Runner.app inside-out with '$CODESIGN_IDENTITY'..."
for helper in caos caos-worker-runner caos-ax; do
  sign_target --identifier "com.softmax.caos.runner.macos.${helper}" "$STAGE_APP/Contents/Helpers/$helper"
done
sign_target "$STAGE_APP"
codesign --verify --deep --strict --verbose=2 "$STAGE_APP"

run_target_installer_py() {
  cat <<'PY'
import json, os, pathlib, plistlib, pwd, re, shutil, subprocess, sys, tempfile, time

BUNDLE_ID = "com.softmax.caos.runner.macos"
RUN_LABEL = "com.softmax.caos.runnerd"
LEGACY_RUN_LABEL = "com.athena.caos-runnerd"
TUNNEL_LABEL = "com.softmax.caos.tunnel"
LEGACY_TUNNEL_LABEL = "com.athena.caos-tunnel"

role, server_url, iphone_oid, iphone_udid, override_preflight, skip_launchctl_s, tar_file, remove_tar_s = sys.argv[1:9]
skip_launchctl = skip_launchctl_s == "1"
tar_path = pathlib.Path(tar_file)

def bootout_and_wait(gui_domain: str, label: str) -> None:
    target = f"{gui_domain}/{label}"
    subprocess.run(["launchctl", "bootout", target], stderr=subprocess.DEVNULL)
    deadline = time.monotonic() + 18.0
    while time.monotonic() < deadline:
        if subprocess.run(["launchctl", "print", target], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode != 0:
            break
        time.sleep(0.25)

def bootstrap_service(gui_domain: str, label: str, plist_path: pathlib.Path) -> None:
    target = f"{gui_domain}/{label}"
    for attempt in range(10):
        res = subprocess.run(["launchctl", "bootstrap", gui_domain, str(plist_path)])
        if res.returncode == 0 or subprocess.run(["launchctl", "print", target], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
            break
        if attempt == 9:
            res.check_returncode()
        time.sleep(0.5)
    # RunAtLoad=True starts the service on bootstrap; kickstart without `-k` never SIGKILLs it.
    subprocess.run(["launchctl", "kickstart", target], stderr=subprocess.DEVNULL)

try:
    home = pathlib.Path.home()
    user = pwd.getpwuid(os.getuid()).pw_name
    gui_domain = f"gui/{os.getuid()}"

    support_dir = home / "Library/Application Support/caos-runnerd"
    token_file = support_dir / "runner-token"
    launch_dir = home / "Library/LaunchAgents"
    plist_path = launch_dir / f"{RUN_LABEL}.plist"
    legacy_plist_path = launch_dir / f"{LEGACY_RUN_LABEL}.plist"
    app_parent = home / "Applications"
    app_dest = app_parent / "CAOS Runner.app"

    for d in (support_dir, app_parent, launch_dir, home / "Library/Logs"):
        d.mkdir(parents=True, exist_ok=True)
    os.chmod(support_dir, 0o700)

    if not token_file.is_file() or token_file.stat().st_size == 0:
        sys.stderr.write(f"error: missing non-empty 0600 runner token at {token_file}\n")
        sys.exit(1)
    os.chmod(token_file, 0o600)

    existing_env = {}
    for candidate in (plist_path, legacy_plist_path):
        if candidate.is_file():
            try:
                with candidate.open("rb") as f:
                    existing_env = plistlib.load(f).get("EnvironmentVariables") or {}
                if existing_env:
                    break
            except Exception:
                pass

    if role == "macbook":
        for name in ("macbook-hmac-key", "iphone-paired-hmac-key"):
            kf = support_dir / name
            if not kf.is_file() or kf.stat().st_size < 32:
                sys.stderr.write(f"error: --role macbook requires 0600 HMAC key file at {kf} (>= 32 bytes)\n")
                sys.exit(1)
            os.chmod(kf, 0o600)
        if not iphone_oid:
            iphone_oid = existing_env.get("CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED", "").strip()
        if not re.fullmatch(r"[0-9a-fA-F]{40}", iphone_oid):
            sys.stderr.write("error: --role macbook requires --iphone-paired-worker1-oid <40-hex-sha1>\n")
            sys.exit(1)
        iphone_oid = iphone_oid.lower()
        if not iphone_udid:
            old_pf = existing_env.get("CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED", "")
            m = re.search(r'udid["\')\s.=]+([0-9A-Fa-f]{8}-[0-9A-Fa-f]{16}|[0-9A-Fa-f]{40})', old_pf)
            if m:
                iphone_udid = m.group(1).upper() if "-" in m.group(1) else m.group(1)
        if iphone_udid and not re.fullmatch(r"[0-9A-Za-z-]{8,64}", iphone_udid):
            sys.stderr.write(f"error: invalid --iphone-udid {iphone_udid!r}\n")
            sys.exit(1)

    with tempfile.TemporaryDirectory(prefix="caos-app-unpack-") as td:
        subprocess.run(["tar", "-xzf", str(tar_path), "-C", td], check=True)
        unpacked_app = pathlib.Path(td) / "CAOS Runner.app"
        subprocess.run(["codesign", "--verify", "--deep", "--strict", str(unpacked_app)], check=True)

        local_bin = home / ".local/bin"
        if local_bin.is_dir():
            shutil.copy2(unpacked_app / "Contents/Helpers/caos-ax", local_bin / "caos-ax")
            os.chmod(local_bin / "caos-ax", 0o755)

        if not skip_launchctl:
            bootout_and_wait(gui_domain, LEGACY_RUN_LABEL)
            bootout_and_wait(gui_domain, RUN_LABEL)
        legacy_plist_path.unlink(missing_ok=True)

        prev = app_parent / "CAOS Runner.app.prev"
        shutil.rmtree(prev, ignore_errors=True)
        if app_dest.exists():
            app_dest.rename(prev)
        shutil.move(str(unpacked_app), str(app_dest))
        shutil.rmtree(prev, ignore_errors=True)

    dev_match = (
        f'(hw.get("udid")=={json.dumps(iphone_udid)})'
        if iphone_udid
        else '((hw.get("fidelity") or hw.get("reality"))=="physical" and (hw.get("productFamily") or hw.get("deviceType"))=="iPhone")'
    )
    default_iphone_preflight = (
        "xcrun devicectl list devices --quiet --timeout 10 --json-output - | "
        "/usr/bin/python3 -c 'import json,sys; d=json.load(sys.stdin); "
        "ok=any("
        f"{dev_match} and cp.get(\"pairingState\")==\"paired\" "
        "and (cp.get(\"transportType\")==\"wired\" or (cp.get(\"state\") or cp.get(\"tunnelState\"))==\"connected\") "
        "for x in d.get(\"result\",{}).get(\"devices\",[]) "
        "for p in [x.get(\"properties\") or {}] "
        "for hw in [p.get(\"hardware\") or x.get(\"hardwareProperties\") or {}] "
        "for cp in [p.get(\"connection\") or x.get(\"connectionProperties\") or {}]); "
        "sys.exit(0 if ok else 1)'"
    )

    env = {
        "HOME": str(home),
        "USER": user,
        "LOGNAME": user,
        "CAOS_RUNNER_BACKEND": "macos",
        "CAOS_SERVER_URL": server_url,
        "CAOS_RUNNER_TOKEN_FILE": str(token_file),
    }
    gh_helper = home / ".hermes/bin/gh-installation.py"
    if gh_helper.is_file():
        env.update({
            "HERMES_GH_INSTALLATION_REQUIRED": "1",
            "GIT_CONFIG_COUNT": "3",
            "GIT_CONFIG_KEY_0": "credential.useHttpPath",
            "GIT_CONFIG_VALUE_0": "true",
            "GIT_CONFIG_KEY_1": "credential.https://github.com.helper",
            "GIT_CONFIG_VALUE_1": "",
            "GIT_CONFIG_KEY_2": "credential.https://github.com.helper",
            "GIT_CONFIG_VALUE_2": f"!/usr/bin/env HOME={home} /usr/bin/python3 {gh_helper} --git-credential {home}/.local/bin/token-broker /opt/homebrew/bin/gh",
            "CAOS_MACOS_PASSTHROUGH_ENV": "HERMES_GH_INSTALLATION_REQUIRED,GIT_CONFIG_COUNT,GIT_CONFIG_KEY_0,GIT_CONFIG_VALUE_0,GIT_CONFIG_KEY_1,GIT_CONFIG_VALUE_1,GIT_CONFIG_KEY_2,GIT_CONFIG_VALUE_2",
        })

    if role == "mini":
        env["CAOS_HOST_PROFILES"] = "host://darwin-arm64/xcode=6,host://darwin-arm64/gui=1:preserve_home"
        env["CAOS_MACOS_PREFLIGHT_CMD_GUI"] = existing_env.get(
            "CAOS_MACOS_PREFLIGHT_CMD_GUI",
            'launchctl print "gui/$(id -u)" >/dev/null 2>&1',
        )
    else:
        env["CAOS_HOST_PROFILES"] = "host://darwin-arm64/iphone-paired=1:preserve_home,host://darwin-arm64/macbook=1:preserve_home"
        env["CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED"] = override_preflight or default_iphone_preflight
        env["CAOS_MACOS_HMAC_KEY_FILE_MACBOOK"] = f"{support_dir}/macbook-hmac-key"
        env["CAOS_MACOS_HMAC_KEY_FILE_IPHONE_PAIRED"] = f"{support_dir}/iphone-paired-hmac-key"
        env["CAOS_MACOS_WORKER1_OID_IPHONE_PAIRED"] = iphone_oid

    plist_obj = {
        "Label": RUN_LABEL,
        "AssociatedBundleIdentifiers": [BUNDLE_ID],
        "ProcessType": "Interactive",
        "LimitLoadToSessionType": ["Aqua"],
        "ProgramArguments": [f"{app_dest}/Contents/MacOS/CAOSRunner", "--backend=macos"],
        "EnvironmentVariables": env,
        "RunAtLoad": True,
        "KeepAlive": True,
        "ThrottleInterval": 5,
        "ExitTimeOut": 15,
        "StandardOutPath": f"{home}/Library/Logs/caos-runnerd.out.log",
        "StandardErrorPath": f"{home}/Library/Logs/caos-runnerd.err.log",
    }

    tmp = plist_path.with_suffix(".plist.tmp")
    with tmp.open("wb") as f:
        plistlib.dump(plist_obj, f, sort_keys=True)
    os.chmod(tmp, 0o644)
    os.replace(tmp, plist_path)

    # Migrate legacy com.athena.caos-tunnel.plist -> com.softmax.caos.tunnel.plist if present.
    legacy_tunnel = launch_dir / f"{LEGACY_TUNNEL_LABEL}.plist"
    new_tunnel = launch_dir / f"{TUNNEL_LABEL}.plist"
    if legacy_tunnel.is_file():
        with legacy_tunnel.open("rb") as f:
            tunnel_pl = plistlib.load(f)
        tunnel_pl["Label"] = TUNNEL_LABEL
        ttmp = new_tunnel.with_suffix(".plist.tmp")
        with ttmp.open("wb") as f:
            plistlib.dump(tunnel_pl, f, sort_keys=True)
        os.chmod(ttmp, 0o644)
        os.replace(ttmp, new_tunnel)
        if not skip_launchctl:
            bootout_and_wait(gui_domain, LEGACY_TUNNEL_LABEL)
        legacy_tunnel.unlink(missing_ok=True)
        if not skip_launchctl:
            bootstrap_service(gui_domain, TUNNEL_LABEL, new_tunnel)

    if not skip_launchctl:
        bootstrap_service(gui_domain, RUN_LABEL, plist_path)

    print(f"==> Installed signed {app_dest} ({BUNDLE_ID} / {RUN_LABEL}, --role {role})")
finally:
    if remove_tar_s == "1":
        tar_path.unlink(missing_ok=True)
PY
}

STAGE_TAR="$STAGE_ROOT/caos-runner-app.tar.gz"
COPYFILE_DISABLE=1 tar -czf "$STAGE_TAR" -C "$STAGE_ROOT" "CAOS Runner.app"

if [ -n "$REMOTE_HOST" ]; then
  echo "==> Deploying signed CAOS Runner.app to remote host '$REMOTE_HOST' (--role $ROLE)..."
  REMOTE_TAR="/tmp/caos-runner-app.$$.tar.gz"
  scp -q "$STAGE_TAR" "${REMOTE_HOST}:${REMOTE_TAR}"
  REMOTE_CMD="/usr/bin/python3 - $(printf '%q ' "$ROLE" "$SERVER_URL" "$IPHONE_WORKER1_OID" "$IPHONE_UDID" "$OVERRIDE_IPHONE_PREFLIGHT" "$SKIP_LAUNCHCTL" "$REMOTE_TAR" "1")"
  run_target_installer_py | ssh "$REMOTE_HOST" "$REMOTE_CMD"
else
  run_target_installer_py | /usr/bin/python3 - \
    "$ROLE" "$SERVER_URL" "$IPHONE_WORKER1_OID" "$IPHONE_UDID" "$OVERRIDE_IPHONE_PREFLIGHT" "$SKIP_LAUNCHCTL" "$STAGE_TAR" "0"
  codesign -dv --verbose=2 "$HOME/Applications/CAOS Runner.app" 2>&1 | grep -E '^(Executable|Identifier|TeamIdentifier|Authority|Runtime Version)' || true
fi
