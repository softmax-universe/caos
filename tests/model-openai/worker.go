// tests/model-openai — a WORKER test: no client, no repo.
//
// Runs std/model-openai against a stand-in for the Codex backend served by
// this process, and checks the request the backend would have seen and the
// reply llm-step would have been handed.
//
// Covers: llm-step's Messages request arrives as a Responses request (the
// system prompt as instructions, a message's text, its tool call and the
// tool's result as items in order, the tool as a function, streaming with
// nothing stored, and none of the Anthropic-only fields); the token's account
// is named in a header; and the event stream comes back as a Messages
// response: text and tool call kept, reasoning dropped, `tool_use` as the stop
// reason.
//
// ONE STAGE, waited for by polling for the result OBJECT, for the reasons
// tests/model-anthropic gives. NO SECRET IS GRANTED: `test-url` makes the
// worker send a constant token for the account `acct-test`
// (std/model-openai/worker.go).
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

		// The backend's answer, as the events it streams: reasoning, which the
		// worker drops, then text and a tool call, then the finished response
		// with an empty `output`, as the subscription backend sends it.
		usage := map[string]any{"input_tokens": 12, "output_tokens": 7}
		var stream bytes.Buffer
		for _, event := range []map[string]any{
			{"type": "response.created", "response": map[string]any{"id": "resp_1"}},
			{"type": "response.output_item.done", "item": map[string]any{"type": "reasoning", "id": "rs_1", "summary": []any{}}},
			{"type": "response.output_item.done", "item": map[string]any{"type": "message", "role": "assistant",
				"content": []any{map[string]any{"type": "output_text", "text": "Reading b. " + unique}}}},
			{"type": "response.output_item.done", "item": map[string]any{"type": "function_call", "call_id": "call_2",
				"name": "read", "arguments": `{"path":"b"}`}},
			{"type": "response.completed", "response": map[string]any{"id": "resp_1", "model": "gpt-served",
				"status": "completed", "output": []any{}, "usage": usage}},
		} {
			fmt.Fprintf(&stream, "event: %s\ndata: %s\n\n", event["type"], encode(event))
		}
		want := encode(map[string]any{
			"id": "resp_1", "type": "message", "role": "assistant", "model": "gpt-served",
			"content": []any{
				map[string]any{"type": "text", "text": "Reading b. " + unique},
				map[string]any{"type": "tool_use", "id": "call_2", "name": "read", "input": map[string]any{"path": "b"}},
			},
			"stop_reason": "tool_use", "usage": usage,
		})

		var mu sync.Mutex
		var requests []seen
		listener := w.Check(net.Listen("tcp", "0.0.0.0:0"))
		go http.Serve(listener, http.HandlerFunc(func(out http.ResponseWriter, request *http.Request) {
			raw, _ := io.ReadAll(request.Body)
			var body map[string]any
			_ = json.Unmarshal(raw, &body)
			mu.Lock()
			requests = append(requests, seen{request.Header.Clone(), body})
			n := len(requests)
			mu.Unlock()
			if n > 1 {
				http.Error(out, "unscripted request", http.StatusBadRequest)
				return
			}
			out.Header().Set("content-type", "text/event-stream")
			out.Write(stream.Bytes())
		}))
		url := fmt.Sprintf("http://%s:%d/backend-api/codex/responses", address(), listener.Addr().(*net.TCPAddr).Port)

		w.Step("a round is answered through the stand-in at " + url)
		const staged = "/tmp/message"
		w.Must(os.WriteFile(staged, encode(map[string]any{
			"model":         "gpt-test",
			"max_tokens":    100,
			"thinking":      map[string]any{"type": "adaptive"},
			"cache_control": map[string]any{"type": "ephemeral"},
			"system":        "Be brief.",
			"tools": []any{map[string]any{
				"name": "read", "description": "Read a file.", "input_schema": map[string]any{"type": "object"},
			}},
			"messages": []any{
				map[string]any{"role": "user", "content": "Read a, then b."},
				map[string]any{"role": "assistant", "content": []any{
					map[string]any{"type": "thinking", "thinking": "hidden", "signature": "sig"},
					map[string]any{"type": "text", "text": "Reading a."},
					map[string]any{"type": "tool_use", "id": "call_1", "name": "read", "input": map[string]any{"path": "a"}},
				}},
				map[string]any{"role": "user", "content": []any{map[string]any{
					"type": "tool_result", "tool_use_id": "call_1", "content": []any{map[string]any{"type": "text", "text": "A"}},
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
		w.Step("ok: text and tool call kept, reasoning dropped, stop_reason tool_use")

		w.Step("the request is a Responses request for the token's account")
		w.True(len(requests) == 1, "the backend saw %d requests, not 1", len(requests))
		header, body := requests[0].header, requests[0].body
		w.True(strings.HasPrefix(header.Get("authorization"), "Bearer "), "authorization is %q", header.Get("authorization"))
		w.True(header.Get("chatgpt-account-id") == "acct-test", "chatgpt-account-id is %q", header.Get("chatgpt-account-id"))
		w.True(body["model"] == "gpt-test" && body["instructions"] == "Be brief.", "model or instructions wrong: %s", encode(body))
		w.True(body["stream"] == true && body["store"] == false, "not a stored-nowhere stream: %s", encode(body))
		for _, field := range []string{"max_tokens", "thinking", "cache_control", "system", "messages"} {
			_, sent := body[field]
			w.True(!sent, "the Messages field %s was sent on", field)
		}
		wantInput := []any{
			map[string]any{"type": "message", "role": "user", "content": []any{map[string]any{"type": "input_text", "text": "Read a, then b."}}},
			map[string]any{"type": "message", "role": "assistant", "content": []any{map[string]any{"type": "output_text", "text": "Reading a."}}},
			map[string]any{"type": "function_call", "call_id": "call_1", "name": "read", "arguments": `{"path":"a"}`},
			map[string]any{"type": "function_call_output", "call_id": "call_1", "output": "A"},
		}
		w.True(bytes.Equal(encode(body["input"]), encode(wantInput)), "input is %s, not %s", encode(body["input"]), encode(wantInput))
		wantTool := map[string]any{"type": "function", "name": "read", "description": "Read a file.",
			"parameters": map[string]any{"type": "object"}, "strict": false}
		w.True(bytes.Equal(encode(at(body, "tools", 0)), encode(wantTool)), "the tool is declared as %s", encode(at(body, "tools", 0)))
		w.Step("ok: instructions, items in order, the tool as a function, no Messages fields")

		w.Report("model-openai: ALL PASS\n")
	})
}
