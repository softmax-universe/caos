// tests/model-google — a WORKER test: no client, no repo.
//
// Runs std/model-google, through the ready std/model-api-google-gemini-4-carbon
// curry, against a stand-in for the Gemini API served by this process, and
// checks the request the API would have seen and the reply llm-step would have
// been handed.
//
// Covers: llm-step's Messages request arrives as a generateContent request at
// the model's own path (the system prompt as systemInstruction, each message
// as a Content in order, a tool call and its result paired by id and name,
// the tool as a function declaration with its JSON Schema, the curry's
// output cap below llm-step's, the thinking level, and none of the
// Anthropic-only fields); a Gemini thought signature carried in a `google:`
// thinking block goes back on the part after it while another provider's is
// dropped; the key is sent as x-goog-api-key; and the reply comes back as a
// Messages response: its signature as a thinking block, a thought summary
// dropped, text and tool call kept (the call given an id, as Gemini sent
// none), `tool_use` as the stop reason and thinking counted as output.
//
// ONE STAGE, waited for by polling for the result OBJECT, for the reasons
// tests/model-anthropic gives. NO SECRET IS GRANTED: `test-url` makes the
// worker send a constant key (std/model-google/worker.go).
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

func same(got, want any) bool { return bytes.Equal(encode(got), encode(want)) }

func main() {
	w.Main(func() {
		salt := ""
		if w.Exists("/cas/args/test-salt") {
			salt = strings.TrimSpace(w.Read("/cas/args/test-salt"))
		}
		unique := fmt.Sprintf("%d-%d-%s", time.Now().UnixNano(), os.Getpid(), salt)

		// The API's answer: a thought summary, which the worker drops, text
		// carrying a thought signature, then a function call with no id.
		answer := encode(map[string]any{
			"responseId": "resp-1", "modelVersion": "gemini-served",
			"candidates": []any{map[string]any{
				"content": map[string]any{"role": "model", "parts": []any{
					map[string]any{"text": "Thinking it over.", "thought": true},
					map[string]any{"text": "Reading b. " + unique, "thoughtSignature": "sig-b"},
					map[string]any{"functionCall": map[string]any{"name": "read", "args": map[string]any{"path": "b"}}},
				}},
				"finishReason": "STOP",
			}},
			"usageMetadata": map[string]any{"promptTokenCount": 12, "candidatesTokenCount": 5, "thoughtsTokenCount": 2},
		})
		want := encode(map[string]any{
			"id": "resp-1", "type": "message", "role": "assistant", "model": "gemini-served",
			"content": []any{
				map[string]any{"type": "thinking", "thinking": "", "signature": "google:sig-b"},
				map[string]any{"type": "text", "text": "Reading b. " + unique},
				map[string]any{"type": "tool_use", "id": "toolu_google_resp-1_2", "name": "read", "input": map[string]any{"path": "b"}},
			},
			"stop_reason": "tool_use", "usage": map[string]any{"input_tokens": 12, "output_tokens": 7},
		})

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
			if n > 1 {
				http.Error(out, "unscripted request", http.StatusBadRequest)
				return
			}
			out.Header().Set("content-type", "application/json")
			out.Write(answer)
		}))
		url := fmt.Sprintf("http://%s:%d/", address(), listener.Addr().(*net.TCPAddr).Port)

		w.Step("a round is answered through the stand-in at " + url)
		const staged = "/tmp/message"
		w.Must(os.WriteFile(staged, encode(map[string]any{
			"model":         "gemini-4-carbon",
			"max_tokens":    64000,
			"thinking":      map[string]any{"type": "adaptive"},
			"cache_control": map[string]any{"type": "ephemeral"},
			"system":        "Be brief.",
			"tools": []any{map[string]any{
				"name": "read", "description": "Read a file.", "input_schema": map[string]any{"type": "object"},
			}},
			"messages": []any{
				map[string]any{"role": "user", "content": "Read a, then b."},
				map[string]any{"role": "assistant", "content": []any{
					map[string]any{"type": "thinking", "thinking": "", "signature": "google:sig-a"},
					map[string]any{"type": "thinking", "thinking": "hidden", "signature": "another-provider"},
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
		// `affinity`, and on its resident image the worker then ends its job
		// with `caos next` (w.Serve).
		request := w.Caos("prepare-request", "--base:@=/cas/args/model", "--message:@=/cas/message",
			"--request-id="+unique, "--test-url="+url, "--affinity="+unique, "--thinking-level=high")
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
					bodies = append(bodies, map[string]any{"path": r.path, "body": r.body})
				}
				return bodies
			}()))
		w.Step("ok: signature as a thinking block, summary dropped, text and tool call kept, stop_reason tool_use")

		w.Step("the request is a generateContent request for the curried model")
		w.True(len(requests) == 1, "the API saw %d requests, not 1", len(requests))
		path, header, body := requests[0].path, requests[0].header, requests[0].body
		w.True(path == "/v1beta/models/gemini-4-carbon:generateContent", "the request went to %q", path)
		w.True(header.Get("x-goog-api-key") == "test-key", "x-goog-api-key is %q", header.Get("x-goog-api-key"))
		for _, field := range []string{"model", "max_tokens", "thinking", "cache_control", "system", "messages"} {
			_, sent := body[field]
			w.True(!sent, "the Messages field %s was sent on", field)
		}
		wantSystem := map[string]any{"parts": []any{map[string]any{"text": "Be brief."}}}
		w.True(same(body["systemInstruction"], wantSystem), "systemInstruction is %s", encode(body["systemInstruction"]))
		wantContents := []any{
			map[string]any{"role": "user", "parts": []any{map[string]any{"text": "Read a, then b."}}},
			map[string]any{"role": "model", "parts": []any{
				map[string]any{"text": "Reading a.", "thoughtSignature": "sig-a"},
				map[string]any{"functionCall": map[string]any{"id": "call_1", "name": "read", "args": map[string]any{"path": "a"}}},
			}},
			map[string]any{"role": "user", "parts": []any{map[string]any{"functionResponse": map[string]any{
				"id": "call_1", "name": "read", "response": map[string]any{"output": "A"},
			}}}},
		}
		w.True(same(body["contents"], wantContents), "contents is %s, not %s", encode(body["contents"]), encode(wantContents))
		wantTools := []any{map[string]any{"functionDeclarations": []any{map[string]any{
			"name": "read", "description": "Read a file.", "parametersJsonSchema": map[string]any{"type": "object"},
		}}}}
		w.True(same(body["tools"], wantTools), "tools is %s", encode(body["tools"]))
		wantGeneration := map[string]any{"maxOutputTokens": 32768, "thinkingConfig": map[string]any{"thinkingLevel": "high"}}
		w.True(same(body["generationConfig"], wantGeneration), "generationConfig is %s", encode(body["generationConfig"]))
		w.Step("ok: path, key, contents in order with the signature restored, the tool, the curry's cap")

		w.Report("model-google: ALL PASS\n")
	})
}
