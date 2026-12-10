// Unit tests of the `checks` operation's wait (settle). std/go compiles only
// worker.go into the image; run these with `go test` over a copy of
// std/go/prelude holding worker.go and this file.
package main

import (
	"encoding/json"
	"strings"
	"testing"
	"time"
)

// A fake GitHub: each path answers its scripted bodies in turn, the last one
// forever after.
type fake struct {
	script map[string][]string
	calls  map[string]int
}

func (f *fake) get(path string) (any, error) {
	answers := f.script[path]
	i := min(f.calls[path], len(answers)-1)
	f.calls[path]++
	var body any
	if err := json.Unmarshal([]byte(answers[i]), &body); err != nil {
		panic(err)
	}
	return body, nil
}

type clock struct {
	t     time.Time
	slept []time.Duration
}

func (c *clock) now() time.Time        { return c.t }
func (c *clock) sleep(d time.Duration) { c.slept = append(c.slept, d); c.t = c.t.Add(d) }

const (
	pending = `{"check_runs":[{"name":"t","status":"in_progress"}]}`
	passed  = `{"check_runs":[{"name":"t","status":"completed","conclusion":"success"}]}`
	failed  = `{"check_runs":[{"name":"t","status":"completed","conclusion":"failure"}]}`
	none    = `{"statuses":[]}`
)

func op(until time.Time, refs ...string) checksOp {
	return checksOp{"o", "r", refs, until}
}

func TestWaitsInOneRunAndBacksOff(t *testing.T) {
	c := &clock{t: time.Unix(1000, 0)}
	f := &fake{script: map[string][]string{
		"/repos/o/r/commits/a/check-runs?per_page=100": {pending, pending, pending, pending, passed},
		"/repos/o/r/commits/a/status":                  {none},
	}, calls: map[string]int{}}
	commits, settled, reads, err := settle(op(c.t.Add(time.Hour), "a"), f.get, c.sleep, c.now)
	if err != nil || !settled || reads != 5 || commits[0].verdict() != "passing" {
		t.Fatalf("settled=%v reads=%d err=%v verdict=%s", settled, reads, err, commits[0].verdict())
	}
	want := []time.Duration{10 * time.Second, 15 * time.Second, 22500 * time.Millisecond, 33750 * time.Millisecond}
	if len(c.slept) != len(want) {
		t.Fatalf("slept %v", c.slept)
	}
	for i := range want {
		if c.slept[i] != want[i] {
			t.Fatalf("slept %v, want %v", c.slept, want)
		}
	}
}

func TestIntervalCapsAndDeadlineStops(t *testing.T) {
	c := &clock{t: time.Unix(1000, 0)}
	f := &fake{script: map[string][]string{
		"/repos/o/r/commits/a/check-runs?per_page=100": {pending},
		"/repos/o/r/commits/a/status":                  {none},
	}, calls: map[string]int{}}
	_, settled, reads, err := settle(op(c.t.Add(40*time.Minute), "a"), f.get, c.sleep, c.now)
	if err != nil || settled {
		t.Fatalf("settled=%v err=%v", settled, err)
	}
	for _, d := range c.slept {
		if d > maxInterval {
			t.Fatalf("slept %v > cap", d)
		}
	}
	// 15s polling would be 160 reads in 40 minutes; this is all in ONE run.
	if reads > 50 {
		t.Fatalf("%d reads in 40 minutes", reads)
	}
	if c.t.After(time.Unix(1000, 0).Add(40 * time.Minute)) {
		t.Fatalf("overslept the deadline: %v", c.t)
	}
}

func TestFailureSettlesAndOnlyPendingAreReread(t *testing.T) {
	c := &clock{t: time.Unix(1000, 0)}
	f := &fake{script: map[string][]string{
		"/repos/o/r/commits/a/check-runs?per_page=100": {passed},
		"/repos/o/r/commits/a/status":                  {none},
		"/repos/o/r/commits/b/check-runs?per_page=100": {pending, failed},
		"/repos/o/r/commits/b/status":                  {none},
	}, calls: map[string]int{}}
	commits, settled, reads, _ := settle(op(c.t.Add(time.Hour), "a", "b"), f.get, c.sleep, c.now)
	if !settled || reads != 2 || commits[1].verdict() != "failing" {
		t.Fatalf("settled=%v reads=%d", settled, reads)
	}
	if f.calls["/repos/o/r/commits/a/check-runs?per_page=100"] != 1 {
		t.Fatalf("a settled reference was read again: %v", f.calls)
	}
}

func TestNoUntilReadsOnce(t *testing.T) {
	c := &clock{t: time.Unix(1000, 0)}
	f := &fake{script: map[string][]string{
		"/repos/o/r/commits/a/check-runs?per_page=100": {pending},
		"/repos/o/r/commits/a/status":                  {`{"sha":"abc","statuses":[{"state":"pending"}]}`},
	}, calls: map[string]int{}}
	commits, settled, reads, _ := settle(op(time.Unix(0, 0), "a"), f.get, c.sleep, c.now)
	if settled || reads != 1 || len(c.slept) != 0 || commits[0].Status["sha"] != "abc" {
		t.Fatalf("settled=%v reads=%d slept=%v", settled, reads, c.slept)
	}
}

func TestStatusesCount(t *testing.T) {
	c := commitChecks{CheckRuns: []any{}, Status: map[string]any{"statuses": []any{map[string]any{"state": "error"}}}}
	if c.verdict() != "failing" {
		t.Fatal(c.verdict())
	}
}

func TestParseChecksRefusesBadInput(t *testing.T) {
	for _, o := range []operation{
		{Repository: "https://gitlab.com/o/r", References: []string{"a"}},
		{Repository: "https://github.com/o/r", References: []string{"a/../../x"}},
		{Repository: "https://github.com/o/r", References: []string{"a?x=1"}},
		{Repository: "https://github.com/o/r"},
	} {
		if _, err := parseChecks(o); err == nil {
			t.Fatalf("accepted %+v", o)
		}
	}
	c, err := parseChecks(operation{Repository: "https://github.com/o/r.git", References: []string{"feature/x"}})
	if err != nil || c.owner != "o" || c.repo != "r" || !strings.Contains(c.references[0], "feature") {
		t.Fatalf("%+v %v", c, err)
	}
}
