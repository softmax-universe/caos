// The `ci-status` tool's worker. Its docs live in the sibling `.caos-expr`
// here-string, not in this header (SPEC, "CaosTools").
//
// What CI says about a branch on GitHub (design/stack-publish.md,
// "ci-status"), as an ordinary worker (design/tool-contract.md): it holds no
// token, and reads GitHub through its neighbour `DEEP-DEPS/github`, which the
// token is granted to. Each read is one batch there, the check runs and the
// combined status of the reference, and the verdict is worked out in the
// `then` this worker names for it. A wait (`wait-min`) is a chain of such
// reads, each with its own request-id, until CI settles or the time is up.
//
// Stages, by --stage: none (resolve the call and read), and `check` (read
// GitHub's answer, then answer or read again).
package main

import (
	"encoding/json"
	"fmt"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"caos/stack"
	"caos/w"
)

// How often a wait reads CI again. CI moves in minutes; each read is a run.
const poll = 15 * time.Second

var (
	plain = regexp.MustCompile(`^[A-Za-z0-9_./-]+$`)
)

// resolve is the repository and the reference to read: a layer's name (or its
// name without the number) in the stack at root means that layer's branch.
func resolve() (repository, reference string) {
	branch := w.Arg("branch")
	if branch == "" || !plain.MatchString(branch) || strings.Contains(branch, "..") {
		w.Refuse("branch must be a branch name, a layer name or a commit hash, not %q", branch)
	}
	repository = w.Arg("repository")
	reference = branch
	const root = w.Root
	if w.Exists(root) {
		if k := w.Caos("kind", root); k != "tree" {
			w.Refuse("the root is a %s: ci-status takes a stack directory, such as sources/repo", k)
		}
		w.Get(root)
		if repository == "" && w.Exists(root+"/00-base.source.json") {
			var provenance struct {
				Repository string `json:"repository"`
			}
			if json.Unmarshal([]byte(w.Read(root+"/00-base.source.json")), &provenance) == nil {
				repository = provenance.Repository
			}
		}
		for _, entry := range stack.Layout(root) {
			name := entry.Name
			if entry.Number == "" || entry.Number == "00" || (name != branch && entry.Branch != branch) {
				continue
			}
			if w.Caos("kind", entry.Path) == "commit" {
				reference = w.Arg("branch-prefix") + entry.Branch
				break
			}
		}
	}
	if repository == "" {
		w.Refuse("no repository: pass repository, or a stack directory as root whose 00-base.source.json names one")
	}
	return repository, reference
}

func ownerRepo(repository string) (string, string) {
	m := stack.GitHubURL(repository)
	if m == nil {
		w.Refuse("%s is not on github.com, which is where check runs are read", repository)
	}
	return m[2], m[3]
}

// read asks GitHub, through std/github, for the reference's check runs and
// combined status, and names the `check` stage to read the answer.
func read(repository, reference string, deadline int64, n int) {
	owner, repo := ownerRepo(repository)
	base := fmt.Sprintf("/repos/%s/%s/commits/%s", owner, repo, reference)
	batch := w.Check(json.Marshal([]map[string]any{
		stack.API("GET", base+"/check-runs?per_page=100", nil),
		stack.API("GET", base+"/status", nil),
	}))
	id := w.Arg("request-id")
	request := w.Caos("prepare-request", "--base:@=/cas/args/github", "--batch="+string(batch),
		fmt.Sprintf("--request-id=%s-read-%d", id, n))
	then := w.Caos("curry", "--base:@=/cas/args/base", "--worker1:@=/cas/args/worker1",
		"--github:@=/cas/args/github", "--stage=check", "--request-id="+id,
		"--repository="+repository, "--reference="+reference,
		"--deadline="+strconv.FormatInt(deadline, 10), "--read="+strconv.Itoa(n),
		"--wait-min="+w.Arg("wait-min"))
	w.Caos("run-request-then", request, "--then:hash="+then)
}

// checkStage reads GitHub's answer: an error, or the checks, and then either
// the verdict or another read.
func checkStage() {
	var results []map[string]any
	text := w.ReadResult("/cas/args/result")
	if json.Unmarshal([]byte(text), &results) != nil || len(results) != 2 {
		w.Refuse("GitHub's answer was not two results: %s", text)
	}
	for _, r := range results {
		if !stack.OK(r) {
			if message := stack.String(r["error"]); message != "" {
				w.Refuse("%s", message)
			}
			w.Refuse("GitHub answered %v to %s: %v", r["status"], stack.String(r["path"]), r["body"])
		}
	}
	runs, _ := results[0]["body"].(map[string]any)
	status, _ := results[1]["body"].(map[string]any)
	checks := stack.Checks(runs, status)
	named := map[string][]string{}
	for _, c := range checks {
		named[c.Standing] = append(named[c.Standing], c.Name)
	}
	settled := len(named["failing"]) > 0 || len(named["pending"]) == 0
	deadline := w.Check(strconv.ParseInt(w.Arg("deadline"), 10, 64))
	if !settled && time.Now().Unix() < deadline {
		time.Sleep(min(poll, time.Until(time.Unix(deadline, 0))))
		n := w.Check(strconv.Atoi(w.Arg("read")))
		read(w.Arg("repository"), w.Arg("reference"), deadline, n+1)
		return
	}

	var summary string
	switch {
	case len(checks) == 0:
		summary = "no checks"
	case len(named["failing"]) > 0:
		summary = "FAILING: " + strings.Join(named["failing"], ", ")
		if len(named["pending"]) > 0 {
			summary += "; pending: " + strings.Join(named["pending"], ", ")
		}
	case len(named["pending"]) > 0:
		summary = fmt.Sprintf("pending: %s (%d passing)", strings.Join(named["pending"], ", "), len(named["passing"]))
	default:
		summary = fmt.Sprintf("%d passing", len(named["passing"]))
	}
	head := stack.Short(stack.String(status["sha"]))
	var out strings.Builder
	fmt.Fprintf(&out, "checks: %s\nrepository %s  branch %s  head %s\n", summary, w.Arg("repository"), w.Arg("reference"), head)
	order := map[string]int{"failing": 0, "pending": 1, "passing": 2}
	sort.SliceStable(checks, func(i, j int) bool { return order[checks[i].Standing] < order[checks[j].Standing] })
	for _, c := range checks {
		fmt.Fprintf(&out, "%-16s %s", c.State, c.Name)
		if c.URL != "" {
			out.WriteString("  " + c.URL)
		}
		out.WriteString("\n")
	}
	if !settled {
		fmt.Fprintf(&out, "still pending after waiting %s min; run ci-status again to wait longer\n", w.Arg("wait-min"))
	}
	w.Answer(out.String(), false)
}

func main() {
	w.Tool("ci-status: ", func() {
		if w.Arg("stage") == "check" {
			checkStage()
			return
		}
		minutes := 0
		if text := w.Arg("wait-min"); text != "" {
			var err error
			if minutes, err = strconv.Atoi(text); err != nil || minutes < 0 {
				w.Refuse("wait-min is a whole number of minutes, such as 20, not %q", text)
			}
		}
		repository, reference := resolve()
		ownerRepo(repository)
		read(repository, reference, time.Now().Add(time.Duration(minutes)*time.Minute).Unix(), 0)
	})
}
