package stack_test

import (
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// Mock the privileged operations, not flock: prove the shared volume lock is
// held through copy, bind and the database merge, then released on both exits.
func TestSeedNixStoreLockLifetime(t *testing.T) {
	helper, err := filepath.Abs("seed-nix-store.sh")
	if err != nil {
		t.Fatal(err)
	}
	for _, failMount := range []bool{false, true} {
		t.Run(map[bool]string{false: "success", true: "bind-failure"}[failMount], func(t *testing.T) {
			store := t.TempDir()
			script := `source "$HELPER"
assert_locked() {
  if flock -n "$STORE/.caos-seed.lock" true; then
    echo 'lock was not held' >&2
    exit 99
  fi
  echo "$1" >> "$STORE/events"
}
cp() { assert_locked copy; }
nix-store() {
  assert_locked "$1"
  if [ "$1" = --dump-db ]; then echo registration; else
    IFS= read -r registration
    [ "$registration" = registration ] || exit 98
  fi
}
mount() { assert_locked bind; if [ "$FAIL_MOUNT" = yes ]; then return 1; fi; }
seed_nix_store "$STORE"
`
			fail := "no"
			if failMount {
				fail = "yes"
			}
			cmd := exec.Command("bash", "-euo", "pipefail", "-c", script)
			cmd.Env = append(os.Environ(), "HELPER="+helper, "STORE="+store, "FAIL_MOUNT="+fail)
			out, err := cmd.CombinedOutput()
			if failMount == (err == nil) {
				t.Fatalf("unexpected status %v: %s", err, out)
			}
			events, err := os.ReadFile(filepath.Join(store, "events"))
			if err != nil {
				t.Fatal(err)
			}
			want := "copy\n--dump-db\nbind\n"
			if !failMount {
				want += "--load-db\n"
			}
			if string(events) != want {
				t.Fatalf("events %q, want %q: %s", events, want, out)
			}
			if strings.Contains(string(out), "lock was not held") {
				t.Fatal(string(out))
			}
			if err := exec.Command("flock", "-n", filepath.Join(store, ".caos-seed.lock"), "true").Run(); err != nil {
				t.Fatalf("lock leaked after helper: %v", err)
			}
		})
	}
}
