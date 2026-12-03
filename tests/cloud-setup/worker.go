// tests/cloud-setup — a WORKER test over the two programs a cloud container
// runs before Claude Code starts (integrations/claude-code/cloud, and
// design/cloud-setup.md).
//
// The only other check on them is a four-minute cloud round trip. Everything
// here is a fixture: a checkout that pins caos, an install package laid out the
// way a release is, and a dev tree laid out the way `refs/caos/dev` is. No
// network, no server, no client.
//
// WHAT IT GUARDS are two failures that are invisible from inside a session: a
// substitution that silently matches nothing (the session starts and every tool
// call dies for want of --llm-step), and a dev mode that installs a dev client
// while the tools still resolve through the committed pin.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"caos/w"

	"github.com/bitfield/script"
)

const (
	cloud  = "/cas/args/cloud"
	shared = "/cas/args/shared"

	// Distinguishable on sight in a failure, and distinct from each other: the
	// whole point of dev mode is that the second replaces the first.
	pinRev = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	devRev = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

	// A stand-in for the capability to drive a caos server. It must appear in
	// the checkout (that is dev mode) and nowhere in a stamp (those are quoted
	// verbatim into a model's context).
	ticket = "caos://a-dev-ticket"

	base = "https://raw.githubusercontent.com/softmax-universe/caos/main"
)

// Run a command for its effect, failing with its own output as the diagnostic.
func must(dir string, name string, args ...string) string {
	cmd := exec.Command(name, args...)
	cmd.Dir = dir
	out, err := cmd.CombinedOutput()
	w.True(err == nil, "%s %s: %v\n%s", name, strings.Join(args, " "), err, out)
	return strings.TrimRight(string(out), "\n")
}

func git(dir string, args ...string) string { return must(dir, "git", args...) }

// Output without regard to the exit status, for the one thing here whose
// contract is to fail: `caos` with no arguments prints its usage and exits
// NON-ZERO, so asserting the status would fail for a client that works.
func output(name string, args ...string) string {
	out, _ := exec.Command(name, args...).CombinedOutput()
	return strings.TrimRight(string(out), "\n")
}

func write(path, body string, mode os.FileMode) {
	w.Must(os.MkdirAll(filepath.Dir(path), 0o755))
	w.Must(os.WriteFile(path, []byte(body), mode))
}

func read(path string) string { return string(w.Check(os.ReadFile(path))) }

func copyIn(from, to string, mode os.FileMode) { write(to, read(from), mode) }

func readJSON(path string) map[string]any {
	var out map[string]any
	w.Must(json.Unmarshal([]byte(read(path)), &out))
	return out
}

// Every key of a `key=value` stamp.
func stamp(path string) map[string]string {
	out := map[string]string{}
	for _, line := range strings.Split(read(path), "\n") {
		if key, value, ok := strings.Cut(line, "="); ok {
			out[key] = value
		}
	}
	return out
}

// An install package, laid out the way both a GitHub release and a dev tree
// arrive at stage 2. The client is a script rather than a binary because stage 2
// asserts only that what it installed RUNS and prints a usage banner.
func fixtureAssets(dir string) string {
	stub := "#!/bin/sh\necho \"caos: usage: caos <verb> [args]\"\nexit 1\n"
	write(filepath.Join(dir, "caos"), stub, 0o755)
	write(filepath.Join(dir, "git-remote-caos"), stub, 0o755)
	copyIn(filepath.Join(shared, "settings.json"), filepath.Join(dir, "settings.json"), 0o644)
	copyIn(filepath.Join(shared, "mcp.json"), filepath.Join(dir, "mcp.json"), 0o644)
	copyIn(filepath.Join(cloud, "install.go"), filepath.Join(dir, "install.go"), 0o644)
	copyIn(filepath.Join(cloud, "session.go"), filepath.Join(dir, "session.go"), 0o644)
	return dir
}

// A caos CLIENT repo: a lockfile pinning caos by revision and a root expression
// mounting that revision's std at a path of the repo's choosing. Both locators
// carry the pinned rev, which is what stage 1 has to rewrite -- the loader
// refuses a tree whose expression and lockfile disagree.
func fixtureRepo(dir string) string { return fixtureRepoAt(dir, false) }

// The same client repo with its flake and expression in `caos-std/` and the
// loader mounting at `.`: the loader then runs over a directory that does not
// change as the session does.
func fixtureNestedRepo(dir string) string { return fixtureRepoAt(dir, true) }

func fixtureRepoAt(dir string, nested bool) string {
	outputPath, pins := "caos-std", dir
	if nested {
		outputPath, pins = ".", filepath.Join(dir, "caos-std")
	}
	expr := "# the consumer root (design/flake-inputs.md)\n" +
		"run --base:@@=github:softmax-universe/caos?rev=" + pinRev + "&dir=std/flake-input-loader" +
		" --in:@=. --expr=$CAOS_EXPR --input=caos" +
		" --input-tree:@@=github:softmax-universe/caos?rev=" + pinRev + "&dir=std" +
		" --output-path=" + outputPath + "\n"
	lock := `{
  "nodes": {
    "root": { "inputs": { "caos": "caos", "nixpkgs": "nixpkgs" } },
    "nixpkgs": { "locked": { "type": "github", "owner": "NixOS", "repo": "nixpkgs", "rev": "` + devRev + `" } },
    "caos": {
      "locked": { "type": "github", "owner": "softmax-universe", "repo": "caos", "rev": "` + pinRev + `" }
    }
  },
  "root": "root",
  "version": 7
}
`
	write(filepath.Join(pins, ".caos-expr"), expr, 0o644)
	write(filepath.Join(pins, "flake.lock"), lock, 0o644)
	write(filepath.Join(dir, "AGENTS.md"), "a client repo\n", 0o644)
	git(dir, "init", "-q", "-b", "main")
	git(dir, "add", "-A")
	git(dir, "-c", "user.email=test@caos", "-c", "user.name=test", "commit", "-qm", "the client repo")
	return dir
}

// `refs/caos/dev` as `caosd up --iroh` publishes it: the tree, plus the
// x86_64 binaries built from it under dev-bin/.
func fixtureDevTree(dir, assets string) string {
	copyIn(filepath.Join(assets, "caos"), filepath.Join(dir, "dev-bin/caos"), 0o755)
	copyIn(filepath.Join(assets, "git-remote-caos"), filepath.Join(dir, "dev-bin/git-remote-caos"), 0o755)
	for _, name := range []string{"settings.json", "mcp.json"} {
		copyIn(filepath.Join(shared, name), filepath.Join(dir, "integrations/claude-code/shared", name), 0o644)
	}
	for _, name := range []string{"install.go", "session.go"} {
		copyIn(filepath.Join(cloud, name), filepath.Join(dir, "integrations/claude-code/cloud", name), 0o644)
	}
	return dir
}

// The hook command Claude Code will run, out of the settings this wrote. One
// string, because that is what a `command` is -- and the locator inside it has
// to be a shell WORD, quoted, where the same locator in an mcp `args` entry is
// bare argv.
func hookCommand(settings map[string]any, event string) string {
	hooks, ok := settings["hooks"].(map[string]any)
	w.True(ok, "the settings carry no hooks")
	matchers, ok := hooks[event].([]any)
	w.True(ok && len(matchers) > 0, "the settings declare no %s hook", event)
	first, ok := matchers[0].(map[string]any)
	w.True(ok, "%s's first matcher is not an object", event)
	inner, ok := first["hooks"].([]any)
	w.True(ok && len(inner) > 0, "%s's first matcher has no hooks", event)
	entry, ok := inner[0].(map[string]any)
	w.True(ok, "%s's first hook is not an object", event)
	command, _ := entry["command"].(string)
	return command
}

func mcpArgs(config map[string]any) []string {
	servers, ok := config["mcpServers"].(map[string]any)
	w.True(ok, "the user config declares no mcpServers")
	caos, ok := servers["caos"].(map[string]any)
	w.True(ok, "the user config declares no caos server")
	list, _ := caos["args"].([]any)
	var out []string
	for _, item := range list {
		out = append(out, fmt.Sprint(item))
	}
	command, _ := caos["command"].(string)
	w.True(command == "caos", "the caos server's command is %q, not the client on PATH", command)
	return out
}

func main() {
	w.Main(func() {
		w.Do(script.Exec("caos get -r " + cloud))
		w.Do(script.Exec("caos get -r " + shared))

		assets := fixtureAssets("/tmp/assets")
		step := "--llm-step:@@=github:softmax-universe/caos?rev=" + pinRev + "&dir=std/llm-step"
		const serverURL = "http://caos.test"
		const readersArg = "--secret-readers=abcd"
		// A home that does not exist is skipped rather than invented (/home/claude
		// is not on every container), so a fixture home has to be made first.
		w.Must(os.MkdirAll("/tmp/home", 0o755))
		w.Must(os.MkdirAll("/tmp/home1", 0o755))

		// -------------------------------------------------------------------
		w.Step("stage 2 installs the package and writes a user-level config")
		// -------------------------------------------------------------------
		seed := "cccccccccccccccccccccccccccccccccccccccc"
		must("", "go", "run", filepath.Join(assets, "install.go"),
			"--assets="+assets,
			"--caos-std-path=caos-std",
			"--repo=softmax-universe/caos",
			"--commit="+pinRev,
			"--version=build-"+pinRev[:12],
			"--server="+serverURL,
			"--content=git+caos://local?rev="+seed,
			readersArg,
			"--prefix=/tmp/prefix",
			"--homes=/tmp/home",
			"--enable-bash")

		w.True(strings.Contains(output("/tmp/prefix/bin/caos-cli"), "usage:"),
			"the installed client does not run through its own symlink")
		wrapper := read("/tmp/prefix/bin/caos")
		w.True(strings.Contains(wrapper, "CAOS_REV:-build-"+pinRev[:12]),
			"the wrapper does not stamp the build it installed:\n%s", wrapper)
		// The client finds the helper in its OWN directory, which is lib/caos --
		// a helper only in bin is invisible to the git the client shells out to.
		w.Check(os.Stat("/tmp/prefix/lib/caos/git-remote-caos"))
		w.True(stamp("/tmp/prefix/share/caos/build")["commit"] == pinRev,
			"the build record does not name the commit that was installed")

		// The session hook marks an install a fresh setup would not make now, and
		// the wrapper is what turns that into a failure: exit 2 is the code that
		// makes Claude Code block a prompt or a tool call and show the reason.
		const staleMsg = "caos: STALE INSTALL -- test\n"
		write("/tmp/prefix/share/caos/stale-install", staleMsg, 0o644)
		refused := exec.Command("/tmp/prefix/bin/caos", "mcp", "hook")
		var refusedErr strings.Builder
		refused.Stderr = &refusedErr
		err := refused.Run()
		w.True(refused.ProcessState != nil && refused.ProcessState.ExitCode() == 2,
			"a stale-marked client did not exit 2, so Claude Code would not block on it: %v", err)
		w.True(refusedErr.String() == staleMsg,
			"a stale-marked client did not say why: %q", refusedErr.String())
		w.Must(os.Remove("/tmp/prefix/share/caos/stale-install"))
		w.True(strings.Contains(output("/tmp/prefix/bin/caos"), "usage:"),
			"the client does not run again once the stale marker is gone")

		settings := readJSON("/tmp/home/.claude/settings.json")
		prompt := hookCommand(settings, "UserPromptSubmit")
		// THE HOOK CREATES THE SESSION, so it is the hook that must carry
		// the seed. Putting --base only on `mcp serve` left every session
		// seeded from HEAD while everything else about dev mode worked.
		w.True(strings.Contains(prompt, "'"+step+"'"),
			"the prompt hook does not name the step as a quoted shell word: %s", prompt)
		w.True(strings.Contains(prompt, "'--base:@@=git+caos://local?rev="+seed+"'") && strings.Contains(prompt, "'--server="+serverURL+"'") && strings.Contains(prompt, "'"+readersArg+"'"),
			"the prompt hook does not name the server, the content and the readers: %s", prompt)
		// The server is the client's GLOBAL flag: only ahead of `mcp` is it read.
		w.True(strings.Contains(prompt, "caos '--server="+serverURL+"' mcp hook "),
			"the prompt hook does not name the server before `mcp`: %s", prompt)
		w.True(!strings.Contains(prompt, "${CAOS_BIN"),
			"the shared asset's ${CAOS_BIN} placeholder survived into the config: %s", prompt)
		w.True(hookCommand(settings, "SessionStart") == "caos-cloud-session-start",
			"nothing runs the session hook")
		// Claude Code's 60s default kills a resume over iroh, and a killed prompt
		// hook lets the prompt through with no session and no reason.
		promptHook := settings["hooks"].(map[string]any)["UserPromptSubmit"].([]any)[0].(map[string]any)["hooks"].([]any)[0].(map[string]any)
		timeout, _ := promptHook["timeout"].(float64)
		w.True(timeout >= 300, "the prompt hook's timeout is %v, not the 300s a resume over iroh needs", promptHook["timeout"])

		// The slash command that starts a Claude Code session from a recorded caos session.
		// The marker line is what the prompt hook keys on if it is handed the
		// expansion rather than what was typed, so it is asserted, not just the
		// file.
		for name, mode := range map[string]string{
			"fork-caos-session.md": "fork",
		} {
			body, err := os.ReadFile("/tmp/home/.claude/commands/" + name)
			w.Must(err)
			w.True(strings.Contains(string(body), "caos-session-command: "+mode+" $ARGUMENTS"),
				"%s does not carry the marker line the hook keys on:\n%s", name, body)
			w.True(strings.Contains(string(body), `"caos-std/caos-session"`),
				"%s does not send the model to std/caos-session for the history:\n%s", name, body)
		}

		permissions, _ := settings["permissions"].(map[string]any)
		deny := fmt.Sprint(permissions["deny"])
		allow := fmt.Sprint(permissions["allow"])
		w.True(!strings.Contains(deny, "Bash") && strings.Contains(allow, "Bash"),
			"--enable-bash did not move Bash from deny to allow (deny=%s allow=%s)", deny, allow)
		w.True(strings.Contains(deny, "Write"),
			"--enable-bash let Write out of the deny list (deny=%s)", deny)
		for _, tool := range []string{"create_environment", "update_environment", "switch_environment"} {
			w.True(strings.Contains(deny, "mcp__claude-code-remote__"+tool),
				"the deny list lets a session use %s on a cloud environment (deny=%s)", tool, deny)
		}

		args := mcpArgs(readJSON("/tmp/home/.claude.json"))
		w.True(len(args) > 0, "the caos server takes no arguments")
		w.True(contains(args, step), "the tool server does not name the step: %v", args)
		// Its own argv element. Appended to the locator it became one argument,
		// which the client reads as a flag with a nonsense value.
		w.True(contains(args, "--base:@@=git+caos://local?rev="+seed) && contains(args, "--server="+serverURL) && contains(args, readersArg),
			"the tool server is not told the server, the content and the readers, each as its own argument: %v", args)
		w.True(len(args) > 2 && args[0] == "--server="+serverURL && args[1] == "mcp" && args[2] == "serve",
			"the tool server is not named the server before `mcp serve`: %v", args)

		// -------------------------------------------------------------------
		w.Step("stage 1 in dev mode seeds a session and leaves the checkout clean")
		// -------------------------------------------------------------------
		repo := fixtureRepo("/tmp/repo")
		readers := strings.Repeat("ab", 32)
		devTree := fixtureDevTree("/tmp/dev-tree", assets)
		head := git(repo, "rev-parse", "HEAD")
		bootstrap := exec.Command("go", "run", filepath.Join(cloud, "bootstrap.go"),
			"--base="+base,
			"--server="+ticket,
			"--dev-commit="+devRev,
			"--secret-readers="+readers,
			"--dev-tree="+devTree,
			"--prefix=/tmp/prefix1",
			"--share-dir=/tmp/share",
			"--homes=/tmp/home1")
		bootstrap.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+repo)
		bootstrap.Dir = "/tmp"
		out, err := bootstrap.CombinedOutput()
		w.True(err == nil, "stage 1 failed: %v\n%s", err, out)

		w.True(git(repo, "status", "--porcelain") == "",
			"stage 1 left the checkout dirty, which Claude Code's stop hook reports:\n%s",
			git(repo, "status", "--porcelain"))

		dev := stamp("/tmp/share/dev-stamp")
		w.True(dev["rev"] == devRev, "the dev stamp names %q, not the fetched revision", dev["rev"])
		w.True(dev["std_path"] == "caos-std" && dev["repo"] == repo,
			"the dev stamp does not describe the checkout it seeded from: %v", dev)
		// A stamp is quoted verbatim into a model's context by `help`.
		for _, name := range []string{"dev-stamp", "setup-stamp"} {
			body := read("/tmp/share/" + name)
			w.True(!strings.Contains(body, "caos://"),
				"%s carries the ticket, which is the capability to drive the server:\n%s", name, body)
		}
		w.True(stamp("/tmp/share/setup-stamp")["client"] == "dev-"+devRev[:12],
			"the setup stamp does not say the client came from the dev server")

		w.Step("the session's seed commit carries the dev pin, and is unreferenced")
		seedCommit := dev["seed"]
		w.True(len(seedCommit) == 40, "the dev stamp carries no seed commit: %q", seedCommit)
		w.True(git(repo, "rev-parse", seedCommit+"^") == head,
			"the seed commit is not a child of HEAD")
		expr := git(repo, "show", seedCommit+":.caos-expr")
		w.True(!strings.Contains(expr, pinRev),
			"the seed still resolves caos through the committed pin:\n%s", expr)
		for _, dir := range []string{"std/flake-input-loader", "std"} {
			want := ":@@=git+" + ticket + "?rev=" + devRev + "&dir=" + dir
			w.True(strings.Contains(expr, want),
				"the seed's expression does not reach the dev server for %s:\n%s", dir, expr)
		}
		var lock map[string]any
		json.Unmarshal([]byte(git(repo, "show", seedCommit+":flake.lock")), &lock)
		locked := lock["nodes"].(map[string]any)["caos"].(map[string]any)["locked"].(map[string]any)
		w.True(locked["rev"] == devRev && locked["url"] == ticket,
			"the seed's flake.lock disagrees with its expression, which the loader refuses: %v", locked)
		w.True(git(repo, "diff", "--name-only", head, seedCommit) == ".caos-expr\nflake.lock",
			"the seed differs from HEAD in more than the pin:\n%s", git(repo, "diff", "--stat", head, seedCommit))
		// Nothing points at it, so `git push` cannot carry the ticket it holds.
		w.True(!strings.Contains(git(repo, "for-each-ref", "--format=%(objectname)"), seedCommit),
			"a ref points at the seed commit, so a push could carry the ticket")
		w.True(git(repo, "rev-parse", "HEAD") == head, "stage 1 moved the branch")

		w.Step("stage 1 refuses to run without a server to point the session at")
		// ONE TICKET, NAMED ONCE: `--server` is the only place a server is named,
		// and nothing falls back to the environment. A setup line that names none
		// must fail HERE rather than produce a session whose every tool call dies
		// on a missing server.
		noServer := exec.Command("go", "run", filepath.Join(cloud, "bootstrap.go"),
			"--base="+base, "--dev-commit="+devRev, "--dev-tree="+devTree,
			"--prefix=/tmp/prefix2", "--share-dir=/tmp/share2", "--homes=/tmp/home1")
		noServer.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+repo)
		noServer.Dir = "/tmp"
		refusal, err := noServer.CombinedOutput()
		w.True(err != nil, "stage 1 accepted a setup line that names no server:\n%s", refusal)
		w.True(strings.Contains(string(refusal), "--server"),
			"the refusal does not name --server, so nobody can act on it:\n%s", refusal)

		w.Step("stage 1 refuses a dev line that does not name one full commit")
		// A cloud environment re-runs setup only when its text changes, so the
		// line has to NAME the commit. The old mode flag is refused by name, and
		// an abbreviated sha is refused before it could be blamed on the server.
		for _, bad := range []struct{ arg, says string }{
			{"--dev-mode", "--dev-commit"},
			{"--dev-commit=" + devRev[:12], "40-hex"},
		} {
			cmd := exec.Command("go", "run", filepath.Join(cloud, "bootstrap.go"),
				"--base="+base, "--server="+ticket, bad.arg, "--dev-tree="+devTree,
				"--prefix=/tmp/prefix3", "--share-dir=/tmp/share3", "--homes=/tmp/home1")
			cmd.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+repo)
			cmd.Dir = "/tmp"
			refusal, err := cmd.CombinedOutput()
			w.True(err != nil, "stage 1 accepted %s:\n%s", bad.arg, refusal)
			w.True(strings.Contains(string(refusal), bad.says),
				"the refusal of %s does not say %q:\n%s", bad.arg, bad.says, refusal)
		}

		w.Step("a pin kept in caos-std/ is read from there, and the seed repoints it there")
		// The loader mounts at `.` in this layout, so std is at the directory that
		// holds the expression, and the seed has to rewrite THAT expression and lock.
		w.Must(os.MkdirAll("/tmp/home4", 0o755))
		nested := fixtureNestedRepo("/tmp/repo-nested")
		nestedHead := git(nested, "rev-parse", "HEAD")
		nestedBootstrap := exec.Command("go", "run", filepath.Join(cloud, "bootstrap.go"),
			"--base="+base, "--server="+ticket, "--dev-commit="+devRev,
			"--secret-readers="+readers, "--dev-tree="+devTree,
			"--prefix=/tmp/prefix4", "--share-dir=/tmp/share4", "--homes=/tmp/home4")
		nestedBootstrap.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+nested)
		nestedBootstrap.Dir = "/tmp"
		nestedOut, err := nestedBootstrap.CombinedOutput()
		w.True(err == nil, "stage 1 failed on a pin kept in caos-std/: %v\n%s", err, nestedOut)
		nestedDev := stamp("/tmp/share4/dev-stamp")
		w.True(nestedDev["std_path"] == "caos-std" && nestedDev["repo"] == nested,
			"a loader mounting at . in caos-std/ does not put std at caos-std: %v", nestedDev)
		nestedSeed := nestedDev["seed"]
		nestedExpr := git(nested, "show", nestedSeed+":caos-std/.caos-expr")
		for _, dir := range []string{"std/flake-input-loader", "std"} {
			want := ":@@=git+" + ticket + "?rev=" + devRev + "&dir=" + dir
			w.True(strings.Contains(nestedExpr, want),
				"the seed's caos-std/.caos-expr does not reach the dev server for %s:\n%s", dir, nestedExpr)
		}
		w.True(git(nested, "diff", "--name-only", nestedHead, nestedSeed) == "caos-std/.caos-expr\ncaos-std/flake.lock",
			"the seed differs from HEAD in more than the pin in caos-std/:\n%s",
			git(nested, "diff", "--stat", nestedHead, nestedSeed))
		w.True(git(nested, "status", "--porcelain") == "", "stage 1 left the nested checkout dirty")

		w.Step("stage 1 leaves a session ready to start")
		devSettings := readJSON("/tmp/home1/.claude/settings.json")
		w.True(strings.Contains(hookCommand(devSettings, "UserPromptSubmit"), "'--llm-step:@@=git+caos://local?rev="+devRev+"&dir=std/llm-step'"),
			"dev mode does not run the dev tree's step, so the hook would run a step without record mode: %s", hookCommand(devSettings, "UserPromptSubmit"))
		w.True(strings.Contains(hookCommand(devSettings, "UserPromptSubmit"), "'--server="+ticket+"'") &&
			strings.Contains(hookCommand(devSettings, "UserPromptSubmit"), "'--secret-readers="+readers+"'"),
			"the hook is not told the server and the readers by argument: %s", hookCommand(devSettings, "UserPromptSubmit"))
		w.True(git(repo, "remote") == "", "stage 1 added a git remote to the checkout")
		launcher := read("/tmp/prefix1/bin/caos-cloud-session-start")
		w.True(strings.Contains(launcher, "/tmp/share/session.go"),
			"the session hook launcher does not run the hook: %s", launcher)
		w.True(read("/tmp/share/session.go") == read(filepath.Join(cloud, "session.go")),
			"the installed session hook is not the one in the package")
		// Stage 1 ran stage 2 out of the PAYLOAD, which is the whole reason there
		// are two stages: in dev mode that is the working tree.
		devPrompt := hookCommand(readJSON("/tmp/home1/.claude/settings.json"), "UserPromptSubmit")
		w.True(strings.Contains(devPrompt, "--base:@@=git+caos://local?rev="+seedCommit),
			"the session would seed from HEAD rather than from the dev commit: %s", devPrompt)

		// -------------------------------------------------------------------
		w.Step("the session hook fails a cached install the checkout's pin has left")
		// -------------------------------------------------------------------
		// A cached setup is not re-run when the repo moves its pin, so the hook
		// is the only thing that can notice. No std_path in these stamps: the
		// hook then stops before the warm, which would need a server.
		pinRepo := fixtureRepo("/tmp/pin-repo")
		hook := func(shareDir, pin, devRev string) (string, bool) {
			write(filepath.Join(shareDir, "setup-stamp"), "pin="+pin+"\n", 0o644)
			if devRev != "" {
				write(filepath.Join(shareDir, "dev-stamp"), "rev="+devRev+"\n", 0o644)
			}
			cmd := exec.Command("go", "run", filepath.Join(cloud, "session.go"), "--share-dir="+shareDir)
			cmd.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+pinRepo)
			cmd.Dir = "/tmp"
			out, err := cmd.Output()
			w.True(err == nil, "the session hook failed outright: %v", err)
			_, statErr := os.Stat(filepath.Join(shareDir, "stale-install"))
			return string(out), statErr == nil
		}
		hookOut, marked := hook("/tmp/share-current", "softmax-universe/caos@"+pinRev, "")
		w.True(!marked, "the hook marked an install that matches the checkout's pin stale:\n%s", hookOut)
		const otherRev = "dddddddddddddddddddddddddddddddddddddddd"
		hookOut, marked = hook("/tmp/share-moved", "softmax-universe/caos@"+otherRev, "")
		w.True(marked, "the hook let an install from an older pin through:\n%s", hookOut)
		w.True(strings.Contains(hookOut, "STALE INSTALL") && strings.Contains(hookOut, pinRev) &&
			strings.Contains(hookOut, otherRev),
			"the hook's stdout does not name both pins, so nobody can act on it:\n%s", hookOut)
		// Dev mode installs the dev commit whatever the checkout pins.
		hookOut, marked = hook("/tmp/share-dev", "softmax-universe/caos@"+otherRev, devRev)
		w.True(!marked, "the hook failed a dev install over the checkout's pin:\n%s", hookOut)

		// The same check for a pin kept in caos-std/.
		pinRepo = fixtureNestedRepo("/tmp/pin-repo-nested")
		hookOut, marked = hook("/tmp/share-nested-current", "softmax-universe/caos@"+pinRev, "")
		w.True(!marked, "the hook marked an install that matches a caos-std/ pin stale:\n%s", hookOut)
		hookOut, marked = hook("/tmp/share-nested-moved", "softmax-universe/caos@"+otherRev, "")
		w.True(marked, "the hook did not read the pin from caos-std/:\n%s", hookOut)

		// The session base setup computed is a commit; a checkout now at another
		// one is told so, without failing the session.
		write("/tmp/share-content/setup-stamp",
			"pin=softmax-universe/caos@"+pinRev+"\ncontent=github:o/r?rev="+otherRev+"\n", 0o644)
		contentCmd := exec.Command("go", "run", filepath.Join(cloud, "session.go"), "--share-dir=/tmp/share-content")
		contentCmd.Env = append(os.Environ(), "CLAUDE_PROJECT_DIR="+pinRepo)
		contentCmd.Dir = "/tmp"
		contentOut, err := contentCmd.Output()
		w.True(err == nil, "the session hook failed on a stale content commit: %v", err)
		w.True(strings.Contains(string(contentOut), "new sessions start from "+otherRev[:12]),
			"the hook did not say the session base is behind the checkout:\n%s", contentOut)
		_, statErr := os.Stat("/tmp/share-content/stale-install")
		w.True(statErr != nil, "a stale session base failed the session; it should only be noted")

		w.Report(fmt.Sprintf("cloud-setup: stage 2 installed and configured; stage 1 repointed a\n"+
			"checkout at %s and seeded %s\n", devRev[:12], seedCommit[:12]))
	})
}

func contains(haystack []string, needle string) bool {
	for _, item := range haystack {
		if item == needle {
			return true
		}
	}
	return false
}
