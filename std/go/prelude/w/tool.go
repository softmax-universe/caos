package w

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// Root is the only session object supplied to an @root tool. It may be absent.
const Root = "/cas/args/root"

type refusal struct{ msg string }

// Refuse answers an expected user error as a failed result, not a job error.
// Use Tool to catch it. Must, Check and True still fail the job via Main.
func Refuse(format string, a ...any) { panic(refusal{fmt.Sprintf(format, a...)}) }

// Tool runs a tool under Main's infrastructure-error policy, turning only
// Refuse into {stdout, failed}. Prefix includes any desired punctuation.
func Tool(prefix string, body func()) {
	Main(func() {
		defer answerRefusal(prefix)
		body()
	})
}

func answerRefusal(prefix string) {
	r := recover()
	if r == nil {
		return
	}
	no, ok := r.(refusal)
	if !ok {
		panic(r)
	}
	Answer(prefix+no.msg+"\n", true)
}

// OptArg reads an optional blob, preserving spaces (regex replacements and
// messages need them), but removing line endings supplied by a file.
func OptArg(name string) (string, bool) {
	return optArgAt("/cas/args/" + name)
}

func optArgAt(path string) (string, bool) {
	if !Exists(path) {
		return "", false
	}
	return strings.TrimRight(Read(path), "\r\n"), true
}

// Arg reads an optional argument as a trimmed scalar; absent means empty.
func Arg(name string) string { value, _ := OptArg(name); return strings.TrimSpace(value) }

// RequiredArg reads a required nonempty argument, preserving its spaces.
func RequiredArg(name string) string {
	value, ok := OptArg(name)
	if !ok || value == "" {
		Refuse("%s is required", name)
	}
	return value
}

// ArgBool accepts the tools' historical true/false, yes/no and 1/0 spellings.
// A missing or empty value uses fallback (false unless supplied).
func ArgBool(name string, fallback ...bool) bool {
	return argBool(name, Arg(name), fallback...)
}

func argBool(name, value string, fallback ...bool) bool {
	switch strings.ToLower(value) {
	case "":
		return len(fallback) > 0 && fallback[0]
	case "false", "0", "no":
		return false
	case "true", "1", "yes":
		return true
	}
	Refuse("%s is true or false, not %q", name, value)
	return false
}

// Answer writes a reader's {stdout, failed?} result. Marker content has no
// meaning: presence, never prose or an incidental FAILED in stdout, is failure.
func Answer(text string, failed bool) { answer("", text, "", failed, false) }

// AnswerRoot writes a writer's result, linking an existing CAS object as root.
// A failed result carries neither a proposal nor a commit message.
func AnswerRoot(newRoot, text, message string, failed bool) {
	True(failed || newRoot != "", "AnswerRoot needs a root object")
	answer(newRoot, text, message, failed, false)
}

// AnswerDeleted explicitly removes root; omitting root must never imply deletion.
func AnswerDeleted(text, message string) { answer("", text, message, false, true) }

func answer(newRoot, text, message string, failed, deleted bool) {
	dir := Check(os.MkdirTemp("", "caos-answer-"))
	defer os.RemoveAll(dir)
	writeAnswer(dir, newRoot, text, message, failed, deleted)
	Put(dir, "/cas/out")
}

func writeAnswer(dir, newRoot, text, message string, failed, deleted bool) {
	Must(os.WriteFile(filepath.Join(dir, "stdout"), []byte(text), 0o644))
	if failed {
		Must(os.WriteFile(filepath.Join(dir, "failed"), nil, 0o644))
		return
	}
	if newRoot != "" {
		Must(os.Symlink(newRoot, filepath.Join(dir, "root")))
	}
	if deleted {
		Must(os.WriteFile(filepath.Join(dir, "deleted"), nil, 0o644))
	}
	if message != "" {
		Must(os.WriteFile(filepath.Join(dir, "commit-message"), []byte(message), 0o644))
	}
}

// RootDirectory views a tree or gitlink root as a directory without checking
// out its code. code is a fresh CAS destination for a commit's resolved tree;
// missing is a tool-specific explanation for an absent root. Listing stays lazy.
func RootDirectory(code, missing string) string {
	if !Exists(Root) {
		Refuse("%s", missing)
	}
	switch k := Caos("kind", Root); k {
	case "tree":
		return Root
	case "commit":
		Caos("resolve", Hash(Root), "", code)
		return code
	default:
		Refuse("the root is a %s, not a directory", k)
		return ""
	}
}

// ReadResult reads the stdout of a structured tool result. Callers still parse
// operation receipts on failed batches: they need the partial results to reconcile
// effects. The marker is for the model, not a reason to discard those receipts.
func ReadResult(path string) string {
	Get(path)
	True(Check(os.Stat(path)).IsDir(), "tool result must be a tree: %s", path)
	return Read(filepath.Join(path, "stdout"))
}
