// std/model-google: a model for llm-step that calls Google's Gemini API.
//
// llm-step's `model-request` (std/llm-step/src/main.rs, `dispatch_model_round`)
// runs a request per model round in place of calling the API itself. This is
// one. llm-step speaks the Anthropic Messages API, so this translates the
// round's body to a Gemini `generateContent` request and the reply back to a
// Messages response. It is GENERIC: every Gemini model is served by the same
// API, so the model is whatever the body names, and a ready model is a
// one-line curry of this worker with `--model` bound
// (std/model-api-google-gemini-4-carbon). Args, under /cas/args:
//
//	message            the request body llm-step would have posted to /v1/messages
//	request-id         keys the result, so one round's answer is never another's
//	model              the model's id, such as gemini-4-carbon. Nothing here
//	                   reads it: llm-step reads it off this worker's curry and
//	                   puts it in `message`, which is where it is taken from.
//	max-output-tokens  optional: a cap on the reply below llm-step's own, for a
//	                   model that refuses a larger one in a foreground call
//	thinking-level     optional: the model's thinking level (low, medium,
//	                   high); the model's default when absent
//	test-url           tests only, see below
//
// The credential is the `gemini-api-key` secret: a Gemini API key from Google
// AI Studio, sent as `x-goog-api-key`. Usage is billed per token to the key's
// project; some models (Gemini 4 Carbon among them) need the paid tier. In
// your secret store (SPEC.md, "Secrets"):
//
//	name=gemini-api-key
//	value=AIza...
//	reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/model-google
//
// THOUGHT SIGNATURES. A Gemini model may attach an opaque `thoughtSignature`
// to any part of its reply, and wants each one back, on the same part, when
// the conversation is sent again (without them a later round can fail with
// MISSING_THOUGHT_SIGNATURE). llm-step keeps a reply's blocks as they are and
// sends them back, so a signature travels as a Messages `thinking` block, empty,
// whose `signature` is `google:<signature>`, placed just before the block made
// from the part that carried it. On the way back in, such a block's signature
// is put on the next part of the same message. A thinking block without that
// prefix is another provider's and is dropped.
//
// What the translation drops: Anthropic's `thinking` and `cache_control`
// settings (the model thinks at its own level, and caches implicitly), the
// model's thought summaries, an image given by URL rather than inline, and an
// image inside a tool result. A reply that stops at the token cap is returned
// as it is (stop_reason max_tokens): Gemini has no assistant prefill to
// continue it with.
//
// THIS PROGRAM MUST STAY CLOSED. A grant also covers a job whose arg tree is a
// superset of the granted image's (SPEC.md, "Isolation"), so anyone who can run
// a job can add arguments to this one. No argument may choose where the key is
// sent: the host is fixed, and the model id, which lands in the path, must be a
// plain name. `test-url` is the one argument that names a destination, and
// with it the secret is never read: the request carries a constant instead.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"

	"caos/w"
)

const (
	apiBase = "https://generativelanguage.googleapis.com"
	keyFile = "/secret/gemini-api-key"
	// What a request to `test-url` carries in place of the secret.
	testKey = "test-key"

	// Marks a Messages thinking block that carries a Gemini thought signature.
	signaturePrefix = "google:"
	// Prefixes a tool call id this worker makes up for a call that had none.
	callPrefix = "toolu_google_"

	maxAttempts = 4
)

// A model id goes into the request's path, so it may not be anything that
// changes the path: no slash, no colon, no dot-dot.
var modelID = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]*$`)

// What may stand in a tool call id, as the Messages API allows it.
var idUnsafe = regexp.MustCompile(`[^A-Za-z0-9_-]`)

var client = &http.Client{
	// A hard prompt at a high thinking level can take many minutes.
	Timeout: 15 * time.Minute,
	// A redirect would carry the key to wherever it points.
	CheckRedirect: func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	},
}

func decode(data []byte, what string) map[string]any {
	decoder := json.NewDecoder(bytes.NewReader(data))
	// Numbers pass through as written.
	decoder.UseNumber()
	var value map[string]any
	w.True(decoder.Decode(&value) == nil && value != nil, "model-google: %s is not a JSON object", what)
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

func str(value any) string {
	s, _ := value.(string)
	return s
}

// count is a JSON number as an integer, or 0.
func count(value any) int64 {
	switch n := value.(type) {
	case json.Number:
		if i, err := n.Int64(); err == nil {
			return i
		}
		if f, err := n.Float64(); err == nil {
			return int64(f)
		}
	case float64:
		return int64(n)
	}
	return 0
}

// text is a Messages `system` or tool-result `content`: a string, or the text
// blocks of an array.
func text(value any) string {
	if s, ok := value.(string); ok {
		return s
	}
	var parts []string
	for _, block := range objects(value) {
		if s, ok := block["text"].(string); ok && block["type"] == "text" {
			parts = append(parts, s)
		}
	}
	return strings.Join(parts, "\n")
}

// inline is a Messages image as a Gemini part, when its data is inline.
func inline(source any) map[string]any {
	s, _ := source.(map[string]any)
	if s["type"] != "base64" {
		return nil
	}
	return map[string]any{"inlineData": map[string]any{"mimeType": s["media_type"], "data": s["data"]}}
}

// toolConfig is a Messages `tool_choice` as Gemini's, or nil for the default.
func toolConfig(choice any) map[string]any {
	c, _ := choice.(map[string]any)
	config := map[string]any{}
	switch c["type"] {
	case "any":
		config["mode"] = "ANY"
	case "tool":
		config["mode"] = "ANY"
		config["allowedFunctionNames"] = []any{c["name"]}
	case "none":
		config["mode"] = "NONE"
	default:
		return nil
	}
	return map[string]any{"functionCallingConfig": config}
}

// translate is the model's id and the generateContent request for a Messages
// request body. `limit`, when not 0, caps the reply's tokens; `level`, when not
// empty, is the thinking level.
func translate(body map[string]any, limit int64, level string) (string, map[string]any) {
	model := str(body["model"])
	w.True(modelID.MatchString(model) && !strings.HasPrefix(model, "claude"),
		"model-google: %q is not a Gemini model id: bind --model=<a Gemini model, such as gemini-4-carbon> on this worker", model)

	// Each message is one Content, its blocks the parts in order. A tool
	// result names its function, which Messages does not carry, so the names
	// of earlier calls are kept by id.
	names := map[string]string{}
	contents := []any{}
	for _, message := range objects(body["messages"]) {
		role := "user"
		if message["role"] == "assistant" {
			role = "model"
		}
		var parts []any
		// A thought signature waiting for the part it was sent on.
		pending := ""
		add := func(part map[string]any) {
			if pending != "" {
				part["thoughtSignature"] = pending
				pending = ""
			}
			parts = append(parts, part)
		}
		if s, ok := message["content"].(string); ok && s != "" {
			add(map[string]any{"text": s})
		}
		for _, block := range objects(message["content"]) {
			switch block["type"] {
			case "text":
				if s := str(block["text"]); s != "" {
					add(map[string]any{"text": s})
				}
			case "image":
				if part := inline(block["source"]); part != nil {
					add(part)
				}
			case "thinking":
				if signature, ours := strings.CutPrefix(str(block["signature"]), signaturePrefix); ours && signature != "" {
					pending = signature
				}
			case "tool_use":
				id, name := str(block["id"]), str(block["name"])
				names[id] = name
				args := block["input"]
				if args == nil {
					args = map[string]any{}
				}
				add(map[string]any{"functionCall": map[string]any{"id": id, "name": name, "args": args}})
			case "tool_result":
				id := str(block["tool_use_id"])
				name := names[id]
				w.True(name != "", "model-google: the tool result for %q answers no earlier tool call", id)
				key := "output"
				if block["is_error"] == true {
					key = "error"
				}
				add(map[string]any{"functionResponse": map[string]any{
					"id": id, "name": name, "response": map[string]any{key: text(block["content"])},
				}})
			}
		}
		// A signature the model put on a part with nothing in it.
		if pending != "" {
			parts = append(parts, map[string]any{"text": "", "thoughtSignature": pending})
		}
		if len(parts) > 0 {
			contents = append(contents, map[string]any{"role": role, "parts": parts})
		}
	}

	request := map[string]any{"contents": contents}
	if system := text(body["system"]); system != "" {
		request["systemInstruction"] = map[string]any{"parts": []any{map[string]any{"text": system}}}
	}
	var declarations []any
	for _, tool := range objects(body["tools"]) {
		// A typed tool is one Anthropic's servers run, which has no meaning here.
		if kind, typed := tool["type"]; typed && kind != nil && kind != "custom" {
			continue
		}
		schema := tool["input_schema"]
		if schema == nil {
			schema = map[string]any{"type": "object", "properties": map[string]any{}}
		}
		// parametersJsonSchema takes a JSON Schema as it is; `parameters`
		// would take only Google's subset of OpenAPI.
		declarations = append(declarations, map[string]any{
			"name": tool["name"], "description": str(tool["description"]), "parametersJsonSchema": schema,
		})
	}
	if len(declarations) > 0 {
		request["tools"] = []any{map[string]any{"functionDeclarations": declarations}}
		if config := toolConfig(body["tool_choice"]); config != nil {
			request["toolConfig"] = config
		}
	}
	generation := map[string]any{}
	if tokens := count(body["max_tokens"]); tokens > 0 || limit > 0 {
		if limit > 0 && (tokens == 0 || tokens > limit) {
			tokens = limit
		}
		generation["maxOutputTokens"] = tokens
	}
	if level != "" {
		generation["thinkingConfig"] = map[string]any{"thinkingLevel": level}
	}
	if len(generation) > 0 {
		request["generationConfig"] = generation
	}
	return model, request
}

// message is the Messages response for a generateContent response.
func message(model string, response map[string]any) map[string]any {
	candidates := objects(response["candidates"])
	if len(candidates) == 0 {
		feedback, _ := response["promptFeedback"].(map[string]any)
		w.True(false, "model-google: the API answered no candidate (prompt blocked: %v): %s", feedback["blockReason"], encode(response))
	}
	candidate := candidates[0]
	id := str(response["responseId"])
	if id == "" {
		id = strconv.FormatInt(time.Now().UnixNano(), 36)
	}

	content := []any{}
	calls := false
	parts, _ := candidate["content"].(map[string]any)
	for i, part := range objects(parts["parts"]) {
		if signature := str(part["thoughtSignature"]); signature != "" {
			content = append(content, map[string]any{"type": "thinking", "thinking": "", "signature": signaturePrefix + signature})
		}
		// A thought summary is the model's own working, not its reply.
		if part["thought"] == true {
			continue
		}
		if call, ok := part["functionCall"].(map[string]any); ok {
			callID := str(call["id"])
			if callID == "" {
				callID = fmt.Sprintf("%s%s_%d", callPrefix, idUnsafe.ReplaceAllString(id, "_"), i)
			}
			args := call["args"]
			if args == nil {
				args = map[string]any{}
			}
			content = append(content, map[string]any{"type": "tool_use", "id": callID, "name": call["name"], "input": args})
			calls = true
		} else if said := str(part["text"]); said != "" {
			content = append(content, map[string]any{"type": "text", "text": said})
		}
	}

	var stop string
	switch reason := str(candidate["finishReason"]); {
	case reason == "MAX_TOKENS":
		stop = "max_tokens"
	case reason == "STOP" || reason == "" || reason == "FINISH_REASON_UNSPECIFIED":
		stop = "end_turn"
		if calls {
			stop = "tool_use"
		}
	default:
		w.True(false, "model-google: %s stopped with %s: %v", model, reason, candidate["finishMessage"])
	}
	if served := str(response["modelVersion"]); served != "" {
		model = served
	}
	out := map[string]any{
		"id": response["responseId"], "type": "message", "role": "assistant", "model": model,
		"content": content, "stop_reason": stop,
	}
	if usage, ok := response["usageMetadata"].(map[string]any); ok {
		// Thinking is output the key pays for.
		out["usage"] = map[string]any{
			"input_tokens":  count(usage["promptTokenCount"]),
			"output_tokens": count(usage["candidatesTokenCount"]) + count(usage["thoughtsTokenCount"]),
		}
	}
	return out
}

func apiKey() string {
	data, err := os.ReadFile(keyFile)
	w.True(err == nil, "model-google: no key at %s: grant the gemini-api-key secret to std/model-google (SPEC.md, \"Secrets\")", keyFile)
	key := strings.TrimRight(string(data), "\r\n")
	// A line break inside a header value would end the header block early.
	w.True(key != "" && !strings.ContainsAny(key, "\r\n"), "model-google: the gemini-api-key secret is empty or has a line break inside it")
	return key
}

// post sends one request and returns the response body, retrying a 429, a 5xx
// or no response at all.
func post(url, key string, payload []byte) []byte {
	for attempt := 1; ; attempt++ {
		request := w.Check(http.NewRequest("POST", url, bytes.NewReader(payload)))
		request.Header.Set("x-goog-api-key", key)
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
		case status == http.StatusUnauthorized || status == http.StatusForbidden:
			why = fmt.Sprintf("%s: %s (is the gemini-api-key secret a current key, on a project with the tier this model needs?)", response.Status, strings.TrimSpace(string(body)))
		default:
			why = fmt.Sprintf("%s: %s", response.Status, strings.TrimSpace(string(body)))
		}
		retriable := err != nil || status == http.StatusTooManyRequests || status >= 500
		w.True(retriable && attempt < maxAttempts, "model-google: POST %s: %s", url, why)
		wait = min(wait, 60*time.Second)
		fmt.Fprintf(os.Stderr, "model-google: POST %s: %s; retrying in %s (attempt %d/%d)\n", url, why, wait, attempt, maxAttempts)
		time.Sleep(wait)
	}
}

// optional is an argument's value, trimmed, or "" when it is not bound.
func optional(name string) string {
	if !w.Exists("/cas/args/" + name) {
		return ""
	}
	return strings.TrimSpace(w.Read("/cas/args/" + name))
}

// RESIDENT: llm-step gives every round of a session the session as `affinity`,
// and this image allows a process to stay (std/resident-runtime), so one
// process answers them all (w.Serve). Nothing is kept between rounds: each
// reads its own arguments and its own secret.
func main() {
	w.Serve(func(int) {
		body := decode([]byte(w.Read("/cas/args/message")), "message")
		var limit int64
		if given := optional("max-output-tokens"); given != "" {
			parsed, err := strconv.ParseInt(given, 10, 64)
			w.True(err == nil && parsed > 0, "model-google: --max-output-tokens is not a positive count: %q", given)
			limit = parsed
		}
		model, request := translate(body, limit, optional("thinking-level"))

		base, key := apiBase, ""
		if w.Exists("/cas/args/test-url") {
			base, key = strings.TrimRight(optional("test-url"), "/"), testKey
		} else {
			key = apiKey()
		}
		url := base + "/v1beta/models/" + model + ":generateContent"
		response := decode(post(url, key, encode(request)), "the API's response")

		const reply = "/tmp/model-reply.json"
		w.Must(os.WriteFile(reply, encode(message(model, response)), 0o644))
		w.Put(reply, "/cas/out")
	})
}
