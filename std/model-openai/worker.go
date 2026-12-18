// std/model-openai: a model for llm-step that bills a ChatGPT subscription.
//
// llm-step's `model-request` (std/llm-step/src/main.rs, `dispatch_model_round`)
// runs a request per model round in place of calling the API itself. This is
// one. llm-step speaks the Anthropic Messages API, so this translates the
// round's body to an OpenAI Responses request and the reply back to a Messages
// response. Args, under /cas/args:
//
//	message     the request body llm-step would have posted to /v1/messages
//	request-id  keys the result, so one round's answer is never another's
//	test-url    tests only, see below
//
// The body's `model` is sent as it is, so run llm-step with an OpenAI model
// (`--model=gpt-...`).
//
// The credential is the `openai-oauth-token` secret: the ChatGPT access token
// the Codex CLI holds after `codex login` (`tokens.access_token` in
// ~/.codex/auth.json), not an API key. It is sent to the Codex backend, which
// charges the subscription's limits, not per token. In your secret store
// (SPEC.md, "Secrets"):
//
//	name=openai-oauth-token
//	value=eyJ...
//	reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/model-openai
//
// THE TOKEN EXPIRES AND THIS DOES NOT REFRESH IT. A refresh spends the refresh
// token and returns its replacement, and a worker has nowhere to keep one: a
// secret is read-only here, and a credential must not go into the object
// store. Push a fresh access token when this reports the old one expired.
//
// What the translation drops: thinking blocks (the backend's reasoning is not
// carried between rounds), `max_tokens`, `thinking` and `cache_control`, which
// the backend sets for itself, and an image inside a tool result.
//
// THIS PROGRAM MUST STAY CLOSED. A grant also covers a job whose arg tree is a
// superset of the granted image's (SPEC.md, "Isolation"), so anyone who can run
// a job can add arguments to this one. No argument may choose where the token
// is sent. `test-url` is the one that names a destination, and with it the
// secret is never read: the request carries a constant instead.
package main

import (
	"bufio"
	"bytes"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

	"caos/w"
)

const (
	endpoint  = "https://chatgpt.com/backend-api/codex/responses"
	tokenFile = "/secret/openai-oauth-token"
	// The claim of the access token that names the ChatGPT account.
	authClaim = "https://api.openai.com/auth"

	maxAttempts = 4
)

// What a request to `test-url` carries in place of the secret: a token of the
// same shape, for the account `acct-test`, signed by nobody.
var testToken = "e30." + base64.RawURLEncoding.EncodeToString(
	[]byte(`{"exp":4102444800,"`+authClaim+`":{"chatgpt_account_id":"acct-test"}}`)) + ".test"

var client = &http.Client{
	// A long reasoning round may take several minutes.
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
	w.True(decoder.Decode(&value) == nil && value != nil, "model-openai: %s is not a JSON object", what)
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

// imageURL is a Messages image source as the URL a Responses input_image takes.
func imageURL(source any) string {
	s, _ := source.(map[string]any)
	switch s["type"] {
	case "base64":
		return fmt.Sprintf("data:%v;base64,%v", s["media_type"], s["data"])
	case "url":
		url, _ := s["url"].(string)
		return url
	}
	return ""
}

// translate is the Responses request for a Messages request body.
func translate(body map[string]any) map[string]any {
	model, _ := body["model"].(string)
	w.True(model != "" && !strings.HasPrefix(model, "claude"),
		"model-openai: %q is not an OpenAI model: run llm-step with --model=<an OpenAI model>", model)

	// A message becomes a run of items, in order: its text and images as one
	// message item, each tool call and each tool result as an item of its own.
	items := []any{}
	for _, message := range objects(body["messages"]) {
		role, _ := message["role"].(string)
		textType := "input_text"
		if role == "assistant" {
			textType = "output_text"
		}
		var parts []any
		flush := func() {
			if len(parts) > 0 {
				items = append(items, map[string]any{"type": "message", "role": role, "content": parts})
				parts = nil
			}
		}
		if s, ok := message["content"].(string); ok && s != "" {
			parts = append(parts, map[string]any{"type": textType, "text": s})
		}
		for _, block := range objects(message["content"]) {
			switch block["type"] {
			case "text":
				parts = append(parts, map[string]any{"type": textType, "text": block["text"]})
			case "image":
				if url := imageURL(block["source"]); url != "" {
					parts = append(parts, map[string]any{"type": "input_image", "image_url": url})
				}
			case "tool_use":
				flush()
				items = append(items, map[string]any{
					"type": "function_call", "call_id": block["id"], "name": block["name"],
					"arguments": string(encode(block["input"])),
				})
			case "tool_result":
				flush()
				items = append(items, map[string]any{
					"type": "function_call_output", "call_id": block["tool_use_id"],
					"output": text(block["content"]),
				})
			}
		}
		flush()
	}

	request := map[string]any{
		"model":        model,
		"instructions": text(body["system"]),
		"input":        items,
		// The subscription backend keeps no history and only streams.
		"store":  false,
		"stream": true,
	}
	var tools []any
	for _, tool := range objects(body["tools"]) {
		// A typed tool is one Anthropic's servers run, which has no meaning here.
		if kind, typed := tool["type"]; typed && kind != nil && kind != "custom" {
			continue
		}
		parameters := tool["input_schema"]
		if parameters == nil {
			parameters = map[string]any{"type": "object", "properties": map[string]any{}}
		}
		description, _ := tool["description"].(string)
		tools = append(tools, map[string]any{
			"type": "function", "name": tool["name"], "description": description,
			"parameters": parameters, "strict": false,
		})
	}
	if len(tools) > 0 {
		request["tools"] = tools
		request["tool_choice"] = "auto"
		request["parallel_tool_calls"] = true
	}
	return request
}

// completion reads the backend's event stream: the finished response, and the
// output items it announced on the way.
func completion(stream []byte) (response map[string]any, items []map[string]any) {
	scanner := bufio.NewScanner(bytes.NewReader(stream))
	scanner.Buffer(make([]byte, 0, 1<<20), len(stream)+1)
	for scanner.Scan() {
		data, ok := strings.CutPrefix(scanner.Text(), "data:")
		data = strings.TrimSpace(data)
		if !ok || !strings.HasPrefix(data, "{") {
			continue
		}
		event := decode([]byte(data), "a stream event")
		switch event["type"] {
		case "response.output_item.done":
			if item, ok := event["item"].(map[string]any); ok {
				items = append(items, item)
			}
		case "response.completed", "response.incomplete":
			response, _ = event["response"].(map[string]any)
		case "response.failed", "error":
			w.True(false, "model-openai: the backend reported a failure: %s", data)
		}
	}
	w.Must(scanner.Err())
	w.True(response != nil, "model-openai: the stream ended without a completed response")
	// The finished response repeats the items, but not on every backend
	// version: the announced ones are what is always there.
	if len(items) == 0 {
		items = objects(response["output"])
	}
	return response, items
}

// message is the Messages response for a finished Responses response.
func message(model string, response map[string]any, items []map[string]any) map[string]any {
	content := []any{}
	stop := "end_turn"
	for _, item := range items {
		switch item["type"] {
		case "message":
			for _, part := range objects(item["content"]) {
				said, _ := part["text"].(string)
				if part["type"] == "refusal" {
					said, _ = part["refusal"].(string)
				}
				if said != "" {
					content = append(content, map[string]any{"type": "text", "text": said})
				}
			}
		case "function_call":
			arguments, _ := item["arguments"].(string)
			if strings.TrimSpace(arguments) == "" {
				arguments = "{}"
			}
			content = append(content, map[string]any{
				"type": "tool_use", "id": item["call_id"], "name": item["name"],
				"input": decode([]byte(arguments), fmt.Sprintf("the arguments of the model's call of %v", item["name"])),
			})
			stop = "tool_use"
		}
	}
	details, _ := response["incomplete_details"].(map[string]any)
	if stop != "tool_use" && details["reason"] == "max_output_tokens" {
		stop = "max_tokens"
	}
	if served, ok := response["model"].(string); ok && served != "" {
		model = served
	}
	out := map[string]any{
		"id": response["id"], "type": "message", "role": "assistant", "model": model,
		"content": content, "stop_reason": stop,
	}
	if usage, ok := response["usage"].(map[string]any); ok {
		out["usage"] = map[string]any{"input_tokens": usage["input_tokens"], "output_tokens": usage["output_tokens"]}
	}
	return out
}

func token() string {
	data, err := os.ReadFile(tokenFile)
	w.True(err == nil, "model-openai: no token at %s: grant the openai-oauth-token secret to std/model-openai (SPEC.md, \"Secrets\")", tokenFile)
	t := strings.TrimRight(string(data), "\r\n")
	// A line break inside a header value would end the header block early.
	w.True(t != "" && !strings.ContainsAny(t, "\r\n"), "model-openai: the openai-oauth-token secret is empty or has a line break inside it")
	return t
}

// account is the ChatGPT account a token is for, which the backend wants named
// in a header. A token past its expiry fails here, saying so, rather than as
// an unexplained 401.
func account(token string) string {
	const shape = "model-openai: the openai-oauth-token secret is not a ChatGPT access token (tokens.access_token in ~/.codex/auth.json)"
	parts := strings.Split(token, ".")
	w.True(len(parts) == 3, shape)
	payload, err := base64.RawURLEncoding.DecodeString(strings.TrimRight(parts[1], "="))
	w.True(err == nil, shape)
	var claims map[string]any
	w.True(json.Unmarshal(payload, &claims) == nil, shape)
	if exp, ok := claims["exp"].(float64); ok {
		expiry := time.Unix(int64(exp), 0)
		w.True(time.Now().Before(expiry), "model-openai: the openai-oauth-token secret expired at %s: push a fresh access token (`codex login` renews ~/.codex/auth.json)", expiry.UTC().Format(time.RFC3339))
	}
	auth, _ := claims[authClaim].(map[string]any)
	id, _ := auth["chatgpt_account_id"].(string)
	w.True(id != "", shape)
	return id
}

// post sends one request and returns the response body, retrying a 429, a 5xx
// or no response at all.
func post(url, token, account string, payload []byte) []byte {
	for attempt := 1; ; attempt++ {
		request := w.Check(http.NewRequest("POST", url, bytes.NewReader(payload)))
		request.Header.Set("authorization", "Bearer "+token)
		request.Header.Set("chatgpt-account-id", account)
		request.Header.Set("content-type", "application/json")
		request.Header.Set("accept", "text/event-stream")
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
			why = fmt.Sprintf("%s: %s (is the openai-oauth-token secret current? `codex login` renews ~/.codex/auth.json)", response.Status, strings.TrimSpace(string(body)))
		default:
			why = fmt.Sprintf("%s: %s", response.Status, strings.TrimSpace(string(body)))
		}
		retriable := err != nil || status == http.StatusTooManyRequests || status >= 500
		w.True(retriable && attempt < maxAttempts, "model-openai: POST %s: %s", url, why)
		wait = min(wait, 60*time.Second)
		fmt.Fprintf(os.Stderr, "model-openai: POST %s: %s; retrying in %s (attempt %d/%d)\n", url, why, wait, attempt, maxAttempts)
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
		request := translate(body)
		response, items := completion(post(url, credential, account(credential), encode(request)))

		const reply = "/tmp/model-reply.json"
		w.Must(os.WriteFile(reply, encode(message(request["model"].(string), response, items)), 0o644))
		w.Put(reply, "/cas/out")
	})
}
