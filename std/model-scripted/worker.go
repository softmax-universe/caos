// A scripted model for session tests, as the INNER of an actor (std/actor):
// a pure function from (state, message) to (state', reply).
//
//	script     response-N.json, the reply to the Nth distinct request; where
//	           there is none, the first rules/<name>/ (in name order) whose
//	           `contains` lines are all in the request and whose `lacks`
//	           lines are not answers with its response.json
//	           before-N, optional: the hash of a request to run before the Nth
//	           request is answered, so a test can act while a turn is waiting
//	           on its model (interject, interrupt) without anything polling
//	state      request-N.json; before-N, what that request returned; and
//	           `log`, one line per request saying what answered it
//	message    this request: the body llm-step would have sent to the API
//	reply      the scripted response
//
// std/actor keeps the state on the model's branch, refs/heads/actors/<name>,
// and publishes each new one with a compare-and-swap; a test reads the
// requests back from there. Nothing here touches a ref. A model is made by
// currying std/actor with this as its `inner` (std/llm-test/worker-common.sh,
// `scripted_model`):
//
//	inner = curry <this image> --script:@=<script> --affinity=<ref>
//	model = curry <std/actor> --state-ref=<ref> --affinity=<ref> --inner:hash=<inner>
//
// and llm-step sends it `{message, request-id}`, the contract of an actor.
//
// THIS IS A RESIDENT WORKER (design/daemons.md), compiled (std/go-build) and
// baked into its image (std/image-with-worker). With the `affinity` above, one
// process answers every request for a model, and so does one process of the
// actor wrapper: a model round is three jobs in two warm containers. It keeps
// nothing between jobs.
//
// A REQUEST IS RECOGNIZED BY ITS HASH: one that is already in the state is
// answered again as the request it was, and changes nothing. The state's
// entries are listed, not fetched, to find it.
//
// `before-N` IS A TAIL CALL: the job that finds a new Nth request with a
// before-N ends by running it, with this same job as the callback. The
// callback has the same state and message, so it is the same Nth request, and
// carries what before-N returned as `result`; it is the one that answers. The
// request is on the branch only once that has happened. A second request that
// arrives while before-N runs would also be counted as the Nth; no test sends
// one, since the turn is waiting on this model.
package main

import (
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"caos/w"
)

const (
	args    = "/cas/args"
	message = args + "/message"
	script  = args + "/script"
	state   = args + "/state"
	result  = args + "/result"
	out     = "/tmp/model-out"
)

func main() { w.Serve(func(int) { answer() }) }

func answer() {
	w.GetAll(script)
	body := w.Read(message)

	// Which request this is: the one in the state with this hash, or the next.
	w.Get(state)
	asked := w.Hash(message)
	count, number := 0, 0
	var entries []string
	for _, entry := range w.Check(os.ReadDir(state)) {
		name := entry.Name()
		entries = append(entries, name)
		ordinal, isRequest := strings.CutPrefix(name, "request-")
		ordinal, isJSON := strings.CutSuffix(ordinal, ".json")
		if !isRequest || !isJSON {
			continue
		}
		count++
		if w.Hash(filepath.Join(state, name)) == asked {
			number = w.Check(strconv.Atoi(ordinal))
		}
	}
	fresh := number == 0
	if fresh {
		number = count + 1
	}

	response, answered := respond(number, body)

	w.Must(os.RemoveAll(out))
	w.Must(os.MkdirAll(out, 0o755))
	newState := filepath.Join(out, "state")
	if !fresh {
		// Nothing to record: the state as it came, by its hash.
		w.Must(os.Symlink(state, newState))
	} else {
		before := filepath.Join(script, fmt.Sprintf("before-%d", number))
		ran := w.Exists(result)
		if !ran && w.Exists(before) {
			me := w.Caos("curry", "--base:hash="+w.Hash(args), fmt.Sprintf("--after-before=%d", number))
			w.Caos("run-request-then", strings.TrimSpace(w.Read(before)), "--then:hash="+me)
			return
		}

		// The new state: every entry it had, by its hash, and this request.
		w.Must(os.MkdirAll(newState, 0o755))
		log := ""
		for _, name := range entries {
			if name == "log" {
				log = w.Read(filepath.Join(state, name))
				continue
			}
			w.Must(os.Symlink(filepath.Join(state, name), filepath.Join(newState, name)))
		}
		w.Must(os.Symlink(message, filepath.Join(newState, fmt.Sprintf("request-%d.json", number))))
		log += fmt.Sprintf("round %d: %s\n", number, answered)
		if ran {
			w.Get(result)
			info := w.Check(os.Stat(result))
			w.True(info.Mode().IsRegular(), "before-%d did not return a blob", number)
			w.Must(os.Symlink(result, filepath.Join(newState, fmt.Sprintf("before-%d", number))))
			log += fmt.Sprintf("round %d: before-%d ran\n", number, number)
		}
		w.Must(os.WriteFile(filepath.Join(newState, "log"), []byte(log), 0o644))
	}
	w.Must(os.Symlink(response, filepath.Join(out, "reply")))
	w.Put(out, "/cas/out")
}

// respond is the script's reply to request number, as a path under the
// script, and what to call it in the log: the numbered response, else the
// first rule whose `contains` needles are all in the request and whose `lacks`
// needles are not.
func respond(number int, body string) (path, answered string) {
	numbered := filepath.Join(script, fmt.Sprintf("response-%d.json", number))
	if isFile(numbered) {
		return numbered, fmt.Sprintf("response-%d", number)
	}
	rules, _ := filepath.Glob(filepath.Join(script, "rules", "*"))
	sort.Strings(rules)
	for _, rule := range rules {
		response := filepath.Join(rule, "response.json")
		if !isFile(response) {
			continue
		}
		if holds(filepath.Join(rule, "contains"), body, true) && holds(filepath.Join(rule, "lacks"), body, false) {
			return response, "rule " + filepath.Base(rule)
		}
	}
	shown := body
	if len(shown) > 2000 {
		shown = shown[:2000]
	}
	w.True(false, "model-scripted: request %d is not scripted: %s", number, shown)
	return "", ""
}

// holds reports whether every line of the file (blank ones ignored; no file is
// no lines) is in body, for want, or none of them is, for !want.
func holds(file, body string, want bool) bool {
	if !isFile(file) {
		return true
	}
	for _, needle := range strings.Split(string(w.Check(os.ReadFile(file))), "\n") {
		if needle == "" {
			continue
		}
		if strings.Contains(body, needle) != want {
			return false
		}
	}
	return true
}

func isFile(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular()
}
