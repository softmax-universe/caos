package stack

import (
	"fmt"
	"strings"
	"testing"
)

func TestShort(t *testing.T) {
	for _, s := range []string{"", "abc", "012345678901", "0123456789012345"} {
		if got := Short(s); got != s[:min(len(s), 12)] {
			t.Fatal(s, got)
		}
	}
}
func TestGitHubURL(t *testing.T) {
	for _, s := range []string{"https://github.com/owner/repo", "https://github.com/owner/repo.git/", "https://GITHUB.com:443/owner/repo.git"} {
		m := GitHubURL(s)
		if m == nil || m[2] != "owner" || m[3] != "repo" {
			t.Fatal(s, m)
		}
	}
	for _, s := range []string{"https://github.com.evil/owner/repo", "https://user@github.com/owner/repo", "https://github.com/owner/repo/extra", "https://github.com/owner/repo?x=1", "http://github.com/owner/repo", "git@other.com:owner/repo.git", "git@github.com:owner/repo.git", "ssh://git@github.com/owner/repo"} {
		if GitHubURL(s) != nil {
			t.Fatal(s)
		}
	}
}
func TestLayerName(t *testing.T) {
	for _, s := range []string{"00-base", "01-fix", "99-dirty", "12-a-b"} {
		m := LayerName(s)
		if m == nil || m[1] != s[:2] || m[2] != s[3:] {
			t.Fatal(s, m)
		}
	}
	for _, s := range []string{"1-fix", "001-fix", "01-", "xx-fix", "01-fix\n"} {
		if LayerName(s) != nil {
			t.Fatal(s)
		}
	}
}
func TestGraphQLErrors(t *testing.T) {
	r := map[string]any{"ok": true, "method": "POST", "path": "/graphql", "status": float64(200), "body": map[string]any{"errors": []any{map[string]any{"message": "permission denied"}, map[string]any{"message": "bad query"}}}}
	if OK(r) || !strings.Contains(Why(r), "permission denied") || !strings.Contains(Why(r), "bad query") {
		t.Fatal(Why(r))
	}
	r["body"] = map[string]any{"data": map[string]any{}}
	if !OK(r) {
		t.Fatal("success")
	}
	r["ok"] = false
	r["error"] = "transport error"
	if OK(r) || Why(r) != "transport error" {
		t.Fatal(r)
	}
	delete(r, "error")
	r["skipped"] = true
	if Why(r) != "not attempted: an operation before it failed" {
		t.Fatal(r)
	}
}
func TestCI(t *testing.T) {
	for _, c := range []string{"success", "neutral", "skipped"} {
		if RunStanding("completed", c) != "passing" {
			t.Fatal(c)
		}
	}
	for _, c := range []string{"failure", "cancelled", "timed_out", "action_required", ""} {
		if RunStanding("completed", c) != "failing" {
			t.Fatal(c)
		}
	}
	if RunStanding("in_progress", "") != "pending" || StatusStanding("pending") != "pending" || StatusStanding("error") != "failing" {
		t.Fatal("standing")
	}
	checks := Checks(map[string]any{"check_runs": []any{map[string]any{"name": "test", "status": "completed", "conclusion": "neutral", "details_url": "details"}}}, map[string]any{"statuses": []any{map[string]any{"context": "lint", "state": "pending", "target_url": "lint-url"}}})
	if len(checks) != 2 || checks[0].URL != "details" || checks[0].Standing != "passing" || checks[1].URL != "lint-url" || Verdict(checks) != "pending" || Summary(checks) != "pending: lint (1 passing)" {
		t.Fatal(checks)
	}
	if Verdict(nil) != "" || Summary(nil) != "no checks" {
		t.Fatal("no checks")
	}
	checks = append(checks, Check{Name: "fail", Standing: "failing"})
	if Verdict(checks) != "failing" || Summary(checks) != "FAILING: fail; pending: lint" {
		t.Fatal(Summary(checks))
	}
}
func TestInferTrunk(t *testing.T) {
	for _, tc := range []struct{ in, want string }{{"", "main"}, {"refs/heads/topic", "topic"}, {"topic", "topic"}, {"refs/tags/v1", ""}, {strings.Repeat("a", 40), ""}} {
		if got := InferTrunk(tc.in, "main"); got != tc.want {
			t.Fatal(tc, got)
		}
	}
}
func TestParseEntry(t *testing.T) {
	for _, tc := range []struct {
		name, number, branch, description string
		sidecar                           bool
	}{
		{"00-base", "00", "base", "", false},
		{"01-fix", "01", "fix", "", false},
		{"01-fix.pr.md", "", "", "01-fix", true},
		{"orphan.pr.md", "", "", "orphan", true},
		{".pr.md", "", "", "", true},
		{"1-fix", "", "", "", false},
		{"001-fix", "", "", "", false},
		{"00-base.source.json", "00", "base.source.json", "", false},
		{"notes", "", "", "", false},
	} {
		got := ParseEntry(tc.name)
		if got.Name != tc.name || got.Number != tc.number || got.Branch != tc.branch || got.Description != tc.description || got.IsDescription != tc.sidecar {
			t.Fatalf("%q: %+v", tc.name, got)
		}
	}
}

func TestDescription(t *testing.T) {
	title, body := Description("01-fix", "\n# Fix it\n\nWhy.\n")
	if title != "Fix it" || body != "Why." {
		t.Fatal(title, body)
	}
	for _, tc := range []struct{ text, want string }{
		{"", "01-fix.pr.md is empty; its first line is the PR title"},
		{"#\n", "01-fix.pr.md: the first line is a bare heading marker; the PR title goes there"},
	} {
		t.Run(tc.want, func(t *testing.T) {
			defer func() {
				if got := recover(); got == nil || !strings.Contains(fmt.Sprint(got), tc.want) {
					t.Fatalf("refusal: %v", got)
				}
			}()
			Description("01-fix", tc.text)
		})
	}
}

func TestAPI(t *testing.T) {
	op := API("POST", "/graphql", map[string]any{"query": "query {}"})
	if op["op"] != "api" || op["method"] != "POST" || op["path"] != "/graphql" || op["body"] == nil {
		t.Fatal(op)
	}
}
