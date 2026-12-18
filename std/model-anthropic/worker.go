// std/model-anthropic: a model for llm-step that bills a Claude subscription.
//
// llm-step's `model-request` (std/llm-step/src/main.rs, `dispatch_model_round`)
// runs a request per model round in place of calling the API itself. This is
// one: it takes the round's Messages API body and returns the API's response.
// Args, under /cas/args:
//
//	message     the request body llm-step would have posted to /v1/messages
//	request-id  keys the result, so one round's answer is never another's
//	test-url    tests only, see below
//
// The credential is the `anthropic-oauth-token` secret: an OAuth token of a
// Claude subscription, as `claude setup-token` prints (sk-ant-oat01-...), not
// an API key. Usage is charged to that subscription's limits, not per token.
// In your secret store (SPEC.md, "Secrets"):
//
//	name=anthropic-oauth-token
//	value=sk-ant-oat01-...
//	reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/model-anthropic
//
// Get the secret's value by running `claude setup-token`.
//
// The API accepts such a token only on a request shaped like Claude Code's, so
// `prepare` shapes it: a bearer token under the OAuth beta header, Claude
// Code's first system block, and every caller tool named `mcp__<name>`. The
// reply's tool names are restored, so llm-step sees the names it declared.
//
// A reply that stops at the token cap is continued here, as llm-step does when
// it calls the API itself: a model request owns that (`dispatch_model_round`).
//
// THIS PROGRAM MUST STAY CLOSED. A grant also covers a job whose arg tree is a
// superset of the granted image's (SPEC.md, "Isolation"), so anyone who can run
// a job can add arguments to this one. No argument may choose where the token
// is sent. `test-url` is the one that names a destination, and with it the
// secret is never read: the request carries a constant instead.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"sort"
	"strconv"
	"strings"
	"time"

	"caos/w"
)

const (
	endpoint  = "https://api.anthropic.com/v1/messages"
	tokenFile = "/secret/anthropic-oauth-token"
	// What a request to `test-url` carries in place of the secret.
	testToken = "test-token"

	systemPrefix = "You are Claude Code, Anthropic's official CLI for Claude."
	toolPrefix   = "mcp__"
	// The API's limit on a tool name.
	maxToolName = 64

	maxAttempts      = 4
	maxContinuations = 8
)

var client = &http.Client{
	// A long adaptive-thinking round may take several minutes.
	Timeout: 600 * time.Second,
	// A redirect would carry the token to wherever it points.
	CheckRedirect: func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	},
}

func decode(data []byte, what string) map[string]any {
	decoder := json.NewDecoder(bytes.NewReader(data))
	// Numbers pass through as written.
	decoder.UseNumber()
	var value map[string]any
	w.True(decoder.Decode(&value) == nil && value != nil, "model-anthropic: %s is not a JSON object", what)
	return value
}

func encode(value any) []byte {
	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	w.Must(encoder.Encode(value))
	return bytes.TrimRight(out.Bytes(), "\n")
}

// objects is the JSON objects in an array, or none when value is not an array
// (a message's content may be a plain string).
func objects(value any) []map[string]any {
	var out []map[string]any
	items, _ := value.([]any)
	for _, item := range items {
		if object, ok := item.(map[string]any); ok {
			out = append(out, object)
		}
	}
	return out
}

// prepare shapes body as a Claude Code request, in place, and returns the tool
// names to restore in the reply: wire name -> the caller's name.
func prepare(body map[string]any) map[string]string {
	// Everything that names a caller tool: its declaration, each earlier call
	// of it, and a tool_choice that forces it. A server tool (one with a
	// `type`) keeps its name, which no caller tool may then take.
	var nodes []map[string]any
	used := map[string]bool{}
	for _, tool := range objects(body["tools"]) {
		if kind, typed := tool["type"]; !typed || kind == nil || kind == "custom" {
			nodes = append(nodes, tool)
		} else if name, ok := tool["name"].(string); ok {
			used[name] = true
		}
	}
	for _, message := range objects(body["messages"]) {
		for _, block := range objects(message["content"]) {
			if block["type"] == "tool_use" {
				nodes = append(nodes, block)
			}
		}
	}
	if choice, ok := body["tool_choice"].(map[string]any); ok && choice["type"] == "tool" {
		nodes = append(nodes, choice)
	}
	seen := map[string]bool{}
	var names []string
	for _, node := range nodes {
		if name, ok := node["name"].(string); ok && !used[name] && !seen[name] {
			seen[name] = true
			names = append(names, name)
		}
	}
	// A name that already has the prefix keeps it, so those are placed first:
	// a name that gains the prefix must not take theirs.
	sort.Slice(names, func(i, j int) bool {
		a, b := strings.HasPrefix(names[i], toolPrefix), strings.HasPrefix(names[j], toolPrefix)
		if a != b {
			return a
		}
		return names[i] < names[j]
	})
	forward, restore := map[string]string{}, map[string]string{}
	for _, name := range names {
		base := name
		if !strings.HasPrefix(name, toolPrefix) {
			base = toolPrefix + name
		}
		wire := base[:min(len(base), maxToolName)]
		for n := 1; used[wire]; n++ {
			tag := "_" + strconv.Itoa(n)
			wire = base[:min(len(base), maxToolName-len(tag))] + tag
		}
		used[wire] = true
		forward[name], restore[wire] = wire, name
	}
	for _, node := range nodes {
		if name, ok := node["name"].(string); ok && forward[name] != "" {
			node["name"] = forward[name]
		}
	}

	var system []any
	switch given := body["system"].(type) {
	case string:
		if given != "" {
			system = []any{map[string]any{"type": "text", "text": given}}
		}
	case []any:
		system = given
	}
	first := objects(system)
	if len(first) == 0 || first[0]["text"] != systemPrefix {
		system = append([]any{map[string]any{"type": "text", "text": systemPrefix}}, system...)
	}
	body["system"] = system
	if _, ok := body["max_tokens"]; !ok {
		body["max_tokens"] = 8192
	}
	return restore
}

func token() string {
	data, err := os.ReadFile(tokenFile)
	w.True(err == nil, "model-anthropic: no token at %s: grant the anthropic-oauth-token secret to std/model-anthropic (SPEC.md, \"Secrets\")", tokenFile)
	t := strings.TrimRight(string(data), "\r\n")
	// A line break inside a header value would end the header block early.
	w.True(t != "" && !strings.ContainsAny(t, "\r\n"), "model-anthropic: the anthropic-oauth-token secret is empty or has a line break inside it")
	return t
}

// post sends one request and returns the response body, retrying a 429, a 5xx
// or no response at all.
func post(url, token string, payload []byte) []byte {
	for attempt := 1; ; attempt++ {
		request := w.Check(http.NewRequest("POST", url, bytes.NewReader(payload)))
		request.Header.Set("authorization", "Bearer "+token)
		request.Header.Set("anthropic-version", "2023-06-01")
		request.Header.Set("anthropic-beta", "oauth-2025-04-20")
		request.Header.Set("content-type", "application/json")
		response, err := client.Do(request)
		var body []byte
		status, wait := 0, time.Duration(1<<attempt)*time.Second
		if err == nil {
			status = response.StatusCode
			if seconds, bad := strconv.Atoi(strings.TrimSpace(response.Header.Get("retry-after"))); bad == nil && seconds >= 0 {
				wait = time.Duration(seconds) * time.Second
			}
			body, err = io.ReadAll(response.Body)
			response.Body.Close()
		}
		if err == nil && status/100 == 2 {
			return body
		}
		why := ""
		switch {
		case err != nil:
			why = err.Error()
		case status == http.StatusUnauthorized:
			why = fmt.Sprintf("%s: %s (is the anthropic-oauth-token secret current? `claude setup-token` mints one)", response.Status, strings.TrimSpace(string(body)))
		default:
			why = fmt.Sprintf("%s: %s", response.Status, strings.TrimSpace(string(body)))
		}
		retriable := err != nil || status == http.StatusTooManyRequests || status >= 500
		w.True(retriable && attempt < maxAttempts, "model-anthropic: POST %s: %s", url, why)
		wait = min(wait, 60*time.Second)
		fmt.Fprintf(os.Stderr, "model-anthropic: POST %s: %s; retrying in %s (attempt %d/%d)\n", url, why, wait, attempt, maxAttempts)
		time.Sleep(wait)
	}
}

// RESIDENT: llm-step gives every round of a session the session as `affinity`,
// and this image allows a process to stay (std/resident-runtime), so one
// process answers them all (w.Serve). Nothing is kept between rounds: each
// reads its own arguments and its own secret.
func main() {
	w.Serve(func(int) {
		body := decode([]byte(w.Read("/cas/args/message")), "message")
		url, credential := endpoint, ""
		if w.Exists("/cas/args/test-url") {
			url, credential = strings.TrimSpace(w.Read("/cas/args/test-url")), testToken
		} else {
			credential = token()
		}
		restore := prepare(body)

		var blocks []any
		var response map[string]any
		for continuation := 0; ; continuation++ {
			response = decode(post(url, credential, encode(body)), "the API's response")
			round, ok := response["content"].([]any)
			w.True(ok, "model-anthropic: the API's response has no content array")
			blocks = append(blocks, round...)
			if response["stop_reason"] != "max_tokens" || continuation == maxContinuations {
				break
			}
			// The partial reply becomes the assistant's turn so far, and the
			// model carries on from it. Still under its wire names.
			fmt.Fprintf(os.Stderr, "model-anthropic: hit the token cap; continuing (%d/%d)\n", continuation+1, maxContinuations)
			messages, _ := body["messages"].([]any)
			body["messages"] = append(messages, map[string]any{"role": "assistant", "content": round})
		}
		for _, block := range objects(blocks) {
			if name, ok := block["name"].(string); ok && block["type"] == "tool_use" && restore[name] != "" {
				block["name"] = restore[name]
			}
		}
		response["content"] = blocks

		const reply = "/tmp/model-reply.json"
		w.Must(os.WriteFile(reply, encode(response), 0o644))
		w.Put(reply, "/cas/out")
	})
}
