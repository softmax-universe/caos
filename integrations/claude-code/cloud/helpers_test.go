package cloudhelpers

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestReadLock(t *testing.T) {
	cases := []struct {
		name, data, want string
		bad              bool
	}{
		{"renamed node", `{"root":"project","nodes":{"project":{"inputs":{"caos":"renamed","other":["caos"]}},"renamed":{"locked":{"type":"github","owner":"o","repo":"r","rev":"abc"}}}}`, "o/r@abc", false},
		{"default root", `{"nodes":{"root":{"inputs":{"caos":"c"}},"c":{"locked":{"owner":"x","repo":"y","rev":"def"}}}}`, "x/y@def", false},
		{"follows", `{"nodes":{"root":{"inputs":{"caos":["other"]}}}}`, "", true},
		{"missing node", `{"nodes":{"root":{"inputs":{"caos":"missing"}}}}`, "", true},
		{"missing revision", `{"nodes":{"root":{"inputs":{"caos":"c"}},"c":{"locked":{"owner":"x","repo":"y"}}}}`, "", true},
		{"malformed", `{`, "", true},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "flake.lock")
			if err := os.WriteFile(path, []byte(c.data), 0600); err != nil {
				t.Fatal(err)
			}
			p, err := readLock(path, "caos")
			if c.bad {
				if err == nil {
					t.Fatal("expected failure")
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if got := p.slug() + "@" + p.rev; got != c.want {
				t.Fatalf("got %q want %q", got, c.want)
			}
		})
	}
	if _, err := readLock(filepath.Join(t.TempDir(), "missing"), "caos"); err == nil {
		t.Fatal("missing file accepted")
	}
}

func TestPinDir(t *testing.T) {
	root := t.TempDir()
	if pinDir(root) != root {
		t.Fatal("root pin not selected")
	}
	nested := filepath.Join(root, "caos-std")
	if err := os.Mkdir(nested, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(nested, "flake.lock"), []byte("{}"), 0600); err != nil {
		t.Fatal(err)
	}
	if pinDir(root) != nested {
		t.Fatal("nested pin not selected")
	}
}

func TestShellQuote(t *testing.T) {
	for _, value := range []string{"", "plain", "'\" $HOME $(exit 91); & | `exit 92` \\ \nline"} {
		out, err := exec.Command("bash", "-c", "printf '%s' "+shellQuote(value)).Output()
		if err != nil || string(out) != value {
			t.Fatalf("quote %q: %q %v", value, out, err)
		}
	}
}

func TestClientWrapper(t *testing.T) {
	root := filepath.Join(t.TempDir(), "quotes ' \" $cash $(exit 91)")
	if err := os.MkdirAll(root, 0700); err != nil {
		t.Fatal(err)
	}
	binary := filepath.Join(root, "client")
	if err := os.WriteFile(binary, []byte("#!/bin/bash\nprintf '%s\\n' \"$CAOS_REV\" \"$@\"\n"), 0700); err != nil {
		t.Fatal(err)
	}
	stale := filepath.Join(root, "stale")
	wrapper := filepath.Join(root, "wrapper")
	version := "rev'\" $(exit 91) $HOME \\"
	if err := os.WriteFile(wrapper, []byte(clientWrapper(stale, binary, version)), 0700); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(wrapper, "one ' $two", "three")
	cmd.Env = append(os.Environ(), "CAOS_REV=")
	out, err := cmd.CombinedOutput()
	if err != nil || string(out) != version+"\none ' $two\nthree\n" {
		t.Fatalf("wrapper: %q %v", out, err)
	}
	cmd = exec.Command(wrapper)
	cmd.Env = append(os.Environ(), "CAOS_REV=override")
	out, err = cmd.CombinedOutput()
	if err != nil || string(out) != "override\n" {
		t.Fatalf("override: %q %v", out, err)
	}
	if err := os.WriteFile(stale, []byte("stale fixture"), 0600); err != nil {
		t.Fatal(err)
	}
	out, err = exec.Command(wrapper).CombinedOutput()
	if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != 2 || string(out) != "stale fixture" {
		t.Fatalf("stale: %q %v", out, err)
	}
}

func TestGeneratedHelpers(t *testing.T) {
	out, err := exec.Command("python3", "generate_helpers.py", "--check").CombinedOutput()
	if err != nil {
		t.Fatalf("generated helpers drifted: %s: %v", out, err)
	}
}

func TestCLIHostileArguments(t *testing.T) {
	if _, err := exec.LookPath("jq"); err != nil {
		t.Skip("jq not installed")
	}
	root := t.TempDir()
	bin := filepath.Join(root, "bin")
	if err := os.Mkdir(bin, 0700); err != nil {
		t.Fatal(err)
	}
	// The fake Claude executes the exact hook command emitted by cli/run.
	claude := `#!/usr/bin/env python3
import json, os, subprocess, sys
settings = json.load(open(sys.argv[sys.argv.index('--settings')+1]))
command = settings['hooks']['UserPromptSubmit'][0]['hooks'][0]['command']
p = subprocess.run(['bash', '-c', command], input='{}', text=True, capture_output=True)
assert p.returncode == 0, p.stderr
args = json.loads(p.stdout)
assert args[0] == '--server='+os.environ['CAOS_SERVER_URL'], args
assert '--llm-step:@@='+os.environ['CAOS_STEP'] in args, args
assert '--base:@@='+os.environ['CAOS_BASE'] in args, args
`
	caos := `#!/usr/bin/env python3
import json, sys
if 'serve' in sys.argv:
    print('caos_session')
else:
    print(json.dumps(sys.argv[1:]))
`
	for name, data := range map[string]string{"claude": claude, "caos": caos} {
		if err := os.WriteFile(filepath.Join(bin, name), []byte(data), 0700); err != nil {
			t.Fatal(err)
		}
	}
	hostile := "quote' double\" $cash $(exit 91) `exit 92` & \\"
	cmd := exec.Command("bash", "../cli/run")
	cmd.Env = append(os.Environ(), "PATH="+bin+":"+os.Getenv("PATH"), "CAOS_BIN="+filepath.Join(bin, "caos"), "CAOS_SERVER_URL="+hostile, "CAOS_STEP="+hostile, "CAOS_BASE="+hostile)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("CLI quoting: %s: %v", out, err)
	}
}

func TestStandaloneEntrypointsCompile(t *testing.T) {
	for _, source := range []string{"bootstrap.go", "session.go", "install.go"} {
		t.Run(source, func(t *testing.T) {
			cmd := exec.Command("go", "build", "-o", filepath.Join(t.TempDir(), "command"), source)
			if out, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("single-file build: %s: %v", out, err)
			}
		})
	}
}
