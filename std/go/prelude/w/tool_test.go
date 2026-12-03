package w

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func fakeCaos(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	// Only the protocol edges this SDK uses: fetch a blob, or store a result.
	Must(os.WriteFile(filepath.Join(dir, "caos"), []byte("#!/bin/sh\ncase \"$1\" in\nget) exit 0;;\nput) cp -RL \"$2\" \"$FAKE_OUT\";;\n*) exit 2;;\nesac\n"), 0o755))
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	out := filepath.Join(t.TempDir(), "out")
	t.Setenv("FAKE_OUT", out)
	return out
}

func TestOptArg(t *testing.T) {
	fakeCaos(t)
	path := filepath.Join(t.TempDir(), "arg")
	if v, ok := optArgAt(path); ok || v != "" {
		t.Fatal(v, ok)
	}
	for _, value := range []string{"", " x y \r\n", "line\ninside\n"} {
		Must(os.WriteFile(path, []byte(value), 0o644))
		got, ok := optArgAt(path)
		if !ok || got != strings.TrimRight(value, "\r\n") {
			t.Fatalf("%q -> %q, %v", value, got, ok)
		}
	}
}

func TestArgBool(t *testing.T) {
	for _, value := range []string{"true", "TRUE", "yes", "1"} {
		if !argBool("flag", value) {
			t.Fatal(value)
		}
	}
	for _, value := range []string{"false", "NO", "0", ""} {
		if argBool("flag", value) {
			t.Fatal(value)
		}
	}
	if !argBool("flag", "", true) || argBool("flag", "false", true) {
		t.Fatal("fallback")
	}
	defer func() {
		if _, ok := recover().(refusal); !ok {
			t.Fatal("invalid bool must refuse")
		}
	}()
	argBool("flag", "maybe")
}

func TestAnswers(t *testing.T) {
	for _, tc := range []struct {
		name, root, message string
		failed, deleted     bool
		want                []string
	}{
		{name: "reader", want: []string{"stdout"}},
		{name: "writer", root: "/cas/new-root", message: "commit\n", want: []string{"commit-message", "root", "stdout"}},
		{name: "refused writer", root: "/cas/new-root", message: "ignored", failed: true, want: []string{"failed", "stdout"}},
		{name: "deleted", message: "remove", deleted: true, want: []string{"commit-message", "deleted", "stdout"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			writeAnswer(dir, tc.root, "FAILED can be ordinary output\n", tc.message, tc.failed, tc.deleted)
			var names []string
			for _, e := range Check(os.ReadDir(dir)) {
				names = append(names, e.Name())
			}
			if !reflect.DeepEqual(names, tc.want) {
				t.Fatal(names, tc.want)
			}
			if string(Check(os.ReadFile(filepath.Join(dir, "stdout")))) != "FAILED can be ordinary output\n" {
				t.Fatal("stdout")
			}
			if !tc.failed && tc.root != "" {
				if Check(os.Readlink(filepath.Join(dir, "root"))) != tc.root {
					t.Fatal("root")
				}
			}
		})
	}
}

func TestToolRefusal(t *testing.T) {
	out := fakeCaos(t)
	Tool("example: ", func() { Refuse("bad %s", "input") })
	if string(Check(os.ReadFile(filepath.Join(out, "stdout")))) != "example: bad input\n" || !Exists(filepath.Join(out, "failed")) {
		t.Fatal("refusal result")
	}
}

func TestAnswerRootAndDeleted(t *testing.T) {
	out := fakeCaos(t)
	source := filepath.Join(t.TempDir(), "source")
	Must(os.WriteFile(source, []byte("root object"), 0o644))
	AnswerRoot(source, "done", "message", false)
	if string(Check(os.ReadFile(filepath.Join(out, "root")))) != "root object" {
		t.Fatal("stored root")
	}
	Must(os.RemoveAll(out))
	AnswerDeleted("removed", "remove root")
	if !Exists(filepath.Join(out, "deleted")) || Exists(filepath.Join(out, "root")) {
		t.Fatal("deleted result")
	}
}

func TestInfrastructureFailsJob(t *testing.T) {
	if os.Getenv("CAOS_TEST_INFRA") == "1" {
		Tool("tool: ", func() { Must(errors.New("infrastructure broke")) })
		return
	}
	cmd := exec.Command(os.Args[0], "-test.run=^TestInfrastructureFailsJob$")
	cmd.Env = append(os.Environ(), "CAOS_TEST_INFRA=1")
	out, err := cmd.CombinedOutput()
	var exit *exec.ExitError
	if !errors.As(err, &exit) || exit.ExitCode() != 1 || !strings.Contains(string(out), "FAIL: infrastructure broke") {
		t.Fatalf("%s: %v", out, err)
	}
}

func TestUnexpectedPanicNotRefused(t *testing.T) {
	defer func() {
		if recover() != "bug" {
			t.Fatal("panic swallowed")
		}
	}()
	Tool("tool: ", func() { panic("bug") })
}
