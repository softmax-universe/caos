// Package stack holds the common stack layout and std/github wire contract.
// Remote work still goes through std/github; this package never holds a token.
package stack

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"

	"caos/w"
)

var (
	layerName   = regexp.MustCompile(`^([0-9]{2})-(.+)$`)
	oid         = regexp.MustCompile(`^[0-9a-fA-F]{40}$`)
	githubHTTPS = regexp.MustCompile(`(?i)^https://github\.com(:443)?/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(\.git)?/?$`)
)

// LayerName parses the canonical NN-name layout. Index 1 is NN, 2 is the
// branch suffix. Sidecar recognition belongs to the caller, before this parse.
func LayerName(name string) []string { return layerName.FindStringSubmatch(name) }

// GitHubURL accepts GitHub HTTPS URLs (case-insensitive, including :443).
// Index 2 is the owner and index 3 the repository, without an optional .git.
// Other transports remain unsupported, as in the tools' HTTPS-only policy.
func GitHubURL(url string) []string { return githubHTTPS.FindStringSubmatch(url) }

func String(v any) string {
	s, _ := v.(string)
	return s
}

func Number(v any) int64 {
	f, _ := v.(float64)
	return int64(f)
}

func Object(v any) map[string]any {
	m, _ := v.(map[string]any)
	return m
}

func Why(r map[string]any) string {
	if e := String(r["error"]); e != "" {
		return e
	}
	if r["skipped"] == true {
		return "not attempted: an operation before it failed"
	}
	message := ""
	if body, ok := r["body"].(map[string]any); ok {
		message = String(body["message"])
		if errs, ok := body["errors"].([]any); ok {
			for _, e := range errs {
				if m, ok := e.(map[string]any); ok && String(m["message"]) != "" {
					message += ": " + String(m["message"])
				}
			}
		}
	} else {
		message = String(r["body"])
	}
	return strings.TrimSpace(fmt.Sprintf("%s %s: HTTP %v %s", String(r["method"]), String(r["path"]), r["status"], message))
}

func Short(commit string) string {
	if len(commit) > 12 {
		return commit[:12]
	}
	return commit
}

func CheckBranch(what, branch string) {
	if strings.HasPrefix(branch, "refs/") || exec.Command("git", "check-ref-format", "--branch", branch).Run() != nil {
		w.Refuse("%s %q is not a valid branch name", what, branch)
	}
}

func InferTrunk(requested, defaultBranch string) string {
	switch {
	case requested == "":
		return defaultBranch
	case oid.MatchString(requested):
		return ""
	case strings.HasPrefix(requested, "refs/heads/"):
		return strings.TrimPrefix(requested, "refs/heads/")
	case strings.HasPrefix(requested, "refs/"):
		return ""
	}
	return requested
}

func Description(name, text string) (string, string) {
	lines := strings.Split(text, "\n")
	for i, line := range lines {
		if strings.TrimSpace(line) == "" {
			continue
		}
		title := strings.TrimSpace(strings.TrimLeft(strings.TrimSpace(line), "#"))
		if title == "" {
			w.Refuse("%s.pr.md: the first line is a bare heading marker; the PR title goes there", name)
		}
		return title, strings.TrimSpace(strings.Join(lines[i+1:], "\n"))
	}
	w.Refuse("%s.pr.md is empty; its first line is the PR title", name)
	return "", ""
}

func Results(n int) []map[string]any {
	var rs []map[string]any
	text := w.ReadResult("/cas/args/result")
	if json.Unmarshal([]byte(text), &rs) != nil || (n >= 0 && len(rs) != n) {
		w.Refuse("GitHub's answer was not %d results: %s", n, text)
	}
	return rs
}

func RunStanding(status, conclusion string) string {
	if status != "completed" {
		return "pending"
	}
	switch conclusion {
	case "success", "neutral", "skipped":
		return "passing"
	}
	return "failing"
}

func StatusStanding(state string) string {
	switch state {
	case "success":
		return "passing"
	case "pending":
		return "pending"
	}
	return "failing"
}

func Verdict(checks []Check) string {
	v := ""
	for _, c := range checks {
		switch {
		case c.Standing == "failing":
			return "failing"
		case c.Standing == "pending":
			v = "pending"
		case v == "":
			v = "passing"
		}
	}
	return v
}

func Summary(checks []Check) string {
	named := map[string][]string{}
	for _, c := range checks {
		named[c.Standing] = append(named[c.Standing], c.Name)
	}
	switch {
	case len(checks) == 0:
		return "no checks"
	case len(named["failing"]) > 0:
		text := "FAILING: " + strings.Join(named["failing"], ", ")
		if len(named["pending"]) > 0 {
			text += "; pending: " + strings.Join(named["pending"], ", ")
		}
		return text
	case len(named["pending"]) > 0:
		return fmt.Sprintf("pending: %s (%d passing)", strings.Join(named["pending"], ", "), len(named["passing"]))
	}
	return fmt.Sprintf("%d passing", len(named["passing"]))
}

// Check is one check run or commit status. Its JSON shape is continuation state.
type Check struct {
	Name     string `json:"name"`
	State    string `json:"state"`
	Standing string `json:"standing"`
	URL      string `json:"url"`
}

// Checks combines REST check-runs and commit statuses without changing order.
func Checks(runs, status map[string]any) []Check {
	var checks []Check
	list, _ := runs["check_runs"].([]any)
	for _, raw := range list {
		run := Object(raw)
		state := String(run["conclusion"])
		if state == "" {
			state = String(run["status"])
		}
		url := String(run["html_url"])
		if url == "" {
			url = String(run["details_url"])
		}
		checks = append(checks, Check{String(run["name"]), state, RunStanding(String(run["status"]), String(run["conclusion"])), url})
	}
	list, _ = status["statuses"].([]any)
	for _, raw := range list {
		st := Object(raw)
		checks = append(checks, Check{String(st["context"]), String(st["state"]), StatusStanding(String(st["state"])), String(st["target_url"])})
	}
	return checks
}

// API constructs a std/github REST (or /graphql POST) operation. Authentication
// and execution stay in that worker, not in callers of this SDK.
func API(method, path string, body any) map[string]any {
	op := map[string]any{"op": "api", "method": method, "path": path}
	if body != nil {
		op["body"] = body
	}
	return op
}

// OK also checks GraphQL's errors inside a successful HTTP response.
func OK(r map[string]any) bool {
	if r["ok"] != true {
		return false
	}
	errs, _ := Object(r["body"])["errors"].([]any)
	return len(errs) == 0
}

// Entry is the layout classification of one stack-directory entry. Description
// sidecars are recognized before layer names; they must never become layers.
// Non-layer entries are retained so callers can apply their own metadata policy.
type Entry struct {
	Name, Path, Number, Branch, Description string
	IsDescription                           bool
}

// ParseEntry applies the shared NN-name / NN-name.pr.md naming convention.
func ParseEntry(name string) Entry {
	e := Entry{Name: name}
	if stem, ok := strings.CutSuffix(name, ".pr.md"); ok {
		e.Description, e.IsDescription = stem, true
	} else if m := LayerName(name); m != nil {
		e.Number, e.Branch = m[1], m[2]
	}
	return e
}

// Layout fetches only a directory's listing (not layer trees or PR bodies),
// preserving ReadDir's byte ordering for bottom-to-top traversal.
func Layout(dir string) []Entry {
	w.Get(dir)
	var entries []Entry
	for _, raw := range w.Check(os.ReadDir(dir)) {
		e := ParseEntry(raw.Name())
		e.Path = filepath.Join(dir, e.Name)
		entries = append(entries, e)
	}
	return entries
}
