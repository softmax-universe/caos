// tests/model-anthropic — a WORKER test: no client, no repo.
//
// Runs std/model-anthropic against a stand-in for the Anthropic API served by
// this process, and checks the request the API would have seen and the reply
// llm-step would have been handed.
//
// Covers: the request is shaped as Claude Code's (bearer token under the OAuth
// beta header and no API key, Claude Code's system block ahead of the
// caller's, every caller tool renamed `mcp__<name>` in its declaration and in
// the earlier call of it); a reply that stops at the token cap is continued
// from the partial reply; and the result is the rounds' blocks in order with
// the caller's tool names restored.
//
// ONE STAGE. The stand-in only exists while this container does, and a worker
// may not block on a run, so the model is dispatched with `sub-run` and waited
// for by polling for its result OBJECT: the worker writes its reply as
// canonical JSON, so the blob's id is a function of what the stand-in is
// scripted to answer. That answer carries a string unique to this run, so the
// object cannot already exist (tests/llm-call says how that went wrong once).
//
// NO SECRET IS GRANTED. `test-url` makes the worker send a constant in place of
// the token (std/model-anthropic/worker.go), which is also asserted here.
package main

import (
	"bytes"
	"crypto/sha1"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"

	"caos/w"
)

type seen struct {
	path   string
	header http.Header
	body   map[string]any
}

func encode(value any) []byte {
	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	w.Must(encoder.Encode(value))
	return bytes.TrimRight(out.Bytes(), "\n")
}

// at walks a decoded JSON value by map keys and array indexes.
func at(value any, path ...any) any {
	for _, step := range path {
		switch key := step.(type) {
		case string:
			object, _ := value.(map[string]any)
			value = object[key]
		case int:
			array, _ := value.([]any)
			if key >= len(array) {
				return nil
			}
			value = array[key]
		}
	}
	return value
}

// address is THIS CONTAINER'S address on the network, not 127.0.0.1: the model
// runs in a container of its own, where loopback is itself.
func address() string {
	self := strings.TrimSpace(string(w.Check(os.ReadFile("/etc/hostname"))))
	for _, line := range strings.Split(string(w.Check(os.ReadFile("/etc/hosts"))), "\n") {
		fields := strings.Fields(line)
		for _, name := range fields[min(1, len(fields)):] {
			if name == self {
				return fields[0]
			}
		}
	}
	w.True(false, "no /etc/hosts entry for %s", self)
	return ""
}

func main() {
	w.Main(func() {
		salt := ""
		if w.Exists("/cas/args/test-salt") {
			salt = strings.TrimSpace(w.Read("/cas/args/test-salt"))
		}
		unique := fmt.Sprintf("%d-%d-%s", time.Now().UnixNano(), os.Getpid(), salt)

		// The API's two answers: one cut off at the token cap, then the rest,
		// which calls the tool under the name the API was given for it.
		partial := map[string]any{"type": "text", "text": "part one " + unique}
		rest := map[string]any{"type": "text", "text": "part two"}
		usage := map[string]any{"input_tokens": 12, "output_tokens": 7}
		call := func(name string) map[string]any {
			return map[string]any{"type": "tool_use", "id": "toolu_2", "name": name, "input": map[string]any{"path": "b"}}
		}
		answers := [][]byte{
			encode(map[string]any{"content": []any{partial}, "stop_reason": "max_tokens"}),
			encode(map[string]any{"content": []any{rest, call("mcp__read")}, "stop_reason": "tool_use", "usage": usage}),
		}
		want := encode(map[string]any{"content": []any{partial, rest, call("read")}, "stop_reason": "tool_use", "usage": usage})

		var mu sync.Mutex
		var requests []seen
		listener := w.Check(net.Listen("tcp", "0.0.0.0:0"))
		go http.Serve(listener, http.HandlerFunc(func(out http.ResponseWriter, request *http.Request) {
			raw, _ := io.ReadAll(request.Body)
			var body map[string]any
			_ = json.Unmarshal(raw, &body)
			mu.Lock()
			requests = append(requests, seen{request.URL.Path, request.Header.Clone(), body})
			n := len(requests)
			mu.Unlock()
			if n > len(answers) {
				http.Error(out, "unscripted request", http.StatusBadRequest)
				return
			}
			out.Header().Set("content-type", "application/json")
			out.Write(answers[n-1])
		}))
		url := fmt.Sprintf("http://%s:%d/v1/messages", address(), listener.Addr().(*net.TCPAddr).Port)

		w.Step("a round is answered through the stand-in at " + url)
		const staged = "/tmp/message"
		w.Must(os.WriteFile(staged, encode(map[string]any{
			"model":      "test-model",
			"max_tokens": 100,
			"system":     "Be brief.",
			"tools": []any{map[string]any{
				"name": "read", "description": "Read a file.", "input_schema": map[string]any{"type": "object"},
			}},
			"messages": []any{
				map[string]any{"role": "user", "content": "Read a, then b."},
				map[string]any{"role": "assistant", "content": []any{map[string]any{
					"type": "tool_use", "id": "toolu_1", "name": "read", "input": map[string]any{"path": "a"},
				}}},
				map[string]any{"role": "user", "content": []any{map[string]any{
					"type": "tool_result", "tool_use_id": "toolu_1", "content": "A",
				}}},
			},
		}), 0o644))
		w.Put(staged, "/cas/message")
		// Keyed, as llm-step runs it: the step gives a round its session as
		// `affinity`, and on this resident image the worker then ends its job
		// with `caos next` (w.Serve), which an image that is not resident
		// refuses. So a reply at all is that path working.
		request := w.Caos("prepare-request", "--base:@=/cas/args/model", "--message:@=/cas/message",
			"--request-id="+unique, "--test-url="+url, "--affinity="+unique)
		w.Caos("sub-run", request)

		// A git blob's id: sha1 of `blob <size>\0` and the content.
		oid := fmt.Sprintf("%x", sha1.Sum(append([]byte(fmt.Sprintf("blob %d\x00", len(want))), want...)))
		// A queue, not a latency (AGENTS.md, "A salted suite queues"): the model
		// waits for a runner slot on a busy host. The loop ends on success.
		found := false
		for deadline := time.Now().Add(10 * time.Minute); !found && time.Now().Before(deadline); {
			found = exec.Command("caos", "get-hash", oid, "/cas/reply").Run() == nil
			if !found {
				time.Sleep(250 * time.Millisecond)
			}
		}
		mu.Lock()
		defer mu.Unlock()
		w.True(found, "the model (request %s) never returned %s; the stand-in saw %d request(s): %s",
			request, want, len(requests), encode(func() []any {
				var bodies []any
				for _, r := range requests {
					bodies = append(bodies, r.body)
				}
				return bodies
			}()))
		w.Step("ok: both rounds' blocks, the tool under the caller's name")

		w.Step("the request is shaped as Claude Code's")
		w.True(len(requests) == 2, "the API saw %d requests, not 2", len(requests))
		first, second := requests[0], requests[1]
		w.True(first.path == "/v1/messages", "posted to %s", first.path)
		w.True(first.header.Get("authorization") == "Bearer test-token", "authorization is %q", first.header.Get("authorization"))
		w.True(first.header.Get("anthropic-beta") == "oauth-2025-04-20", "anthropic-beta is %q", first.header.Get("anthropic-beta"))
		w.True(first.header.Get("anthropic-version") == "2023-06-01", "anthropic-version is %q", first.header.Get("anthropic-version"))
		w.True(first.header.Get("x-api-key") == "", "an API key was sent")
		w.True(at(first.body, "system", 0, "text") == "You are Claude Code, Anthropic's official CLI for Claude.",
			"the first system block is %v", at(first.body, "system", 0))
		w.True(at(first.body, "system", 1, "text") == "Be brief.", "the caller's system prompt is %v", at(first.body, "system", 1))
		w.True(at(first.body, "tools", 0, "name") == "mcp__read", "the tool is declared as %v", at(first.body, "tools", 0, "name"))
		w.True(at(first.body, "messages", 1, "content", 0, "name") == "mcp__read",
			"the earlier call names %v", at(first.body, "messages", 1, "content", 0, "name"))
		w.True(at(first.body, "model") == "test-model" && at(first.body, "max_tokens") == float64(100), "model or max_tokens changed")
		w.Step("ok: bearer token, OAuth beta, system prefix, mcp__ tool names")

		w.Step("the capped reply is continued from what was said")
		messages, _ := at(second.body, "messages").([]any)
		w.True(len(messages) == 4, "the continuation carries %d messages, not 4", len(messages))
		w.True(at(messages[3], "role") == "assistant" && at(messages[3], "content", 0, "text") == partial["text"],
			"the continuation does not end with the partial reply: %s", encode(messages[3]))
		w.Step("ok: the partial reply is the assistant's turn so far")

		w.Report("model-anthropic: ALL PASS\n")
	})
}
