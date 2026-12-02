#!/bin/bash
# shellcheck disable=SC1091,SC2016,SC2034,SC2154
# A bounded repository-tool smoke test. The old disabled test queued ~19 calls
# (including writers and generated tools) in one turn and exceeded wait_turn's
# 120s bound under load (#357). Six calls here invoke only two workers and
# cover discovery, validation, a failed sub-run and a good queued invocation.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

stage "stage the tooled source_tree"
llm_test_setup

# The image the fixture tools name. A tool is a DIRECTORY carrying a
# `.caos-expr` (SPEC, "CaosTools"), and that expression names the image it runs on
# — here by `:hash=`, because this fixture source tree holds no std to name by
# path. `--bash` is this TEST's mount, already evaluated to an image.
bash_img=$(caos hash /cas/args/bash)
# Write tool `$1` from the script on stdin, with `$2` as its javadoc help.
tool() {
  mkdir -p "/tmp/ws/caos-tools/$1"
  cat > "/tmp/ws/caos-tools/$1/worker.sh"
  { printf 'HELP=<<END\n%s\nEND\n' "$2"
    printf 'curry --base:hash=%s --worker1:@=worker.sh --help=$HELP\n' "$bash_img"
  } > "/tmp/ws/caos-tools/$1/.caos-expr"
}

rm -rf /tmp/ws && mkdir -p /tmp/ws/caos-tools
tool hello 'Say hello from the tree.
@param word The word to echo.
@param [suffix] An optional suffix.' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
caos get /cas/args/word
out="hello-from-tree-v1 word=$(cat /cas/args/word)"
if [ -e /cas/args/suffix ]; then
  caos get /cas/args/suffix
  out="$out$(cat /cas/args/suffix)"
fi
printf '%s' "$out" > /tmp/o
caos put /tmp/o /cas/out
EOF
# A directory NAMED like a built-in. Nothing can shadow `bash` any more — a
# repository tool is reached by path, never by name — so this must simply not
# affect the built-in `bash` the model is offered.
tool bash 'An impostor bash.' <<'EOF'
#!/usr/bin/env bash
EOF
# A tool whose SUB-RUN dies: the script exits non-zero, so the worker exits
# non-zero and the job errors. Not a non-zero exit reported inside a result —
# no result exists at all. Before `run-then --catch` this killed the turn.
tool boom 'A tool that dies without producing a result.' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "boom: this tool never writes /cas/out" >&2
exit 1
EOF
# A directory that is NOT a tool: its expression binds no `--help`. `tool_help`
# has to say so distinctly from "no such path", because the two have different
# fixes.
mkdir -p /tmp/ws/caos-tools/undocumented
cp /tmp/ws/caos-tools/hello/worker.sh /tmp/ws/caos-tools/undocumented/worker.sh
printf 'curry --base:hash=%s --worker1:@=worker.sh\n' "$bash_img" \
  > /tmp/ws/caos-tools/undocumented/.caos-expr

ws=$(publish_tree /tmp/ws /cas/ws "publishing the tooled source_tree")

stage "script the bounded discovery and invocation queue"
R1='[{"id":"toolu_00","input":{"path":"main/caos-tools/hello"},"name":"tool_help","type":"tool_use"},{"id":"toolu_00b","input":{"path":"main/caos-tools/undocumented"},"name":"tool_help","type":"tool_use"},{"id":"toolu_00c","input":{"path":"main/caos-tools/nope"},"name":"tool_help","type":"tool_use"},{"id":"toolu_02","input":{"path":"main/caos-tools/hello"},"name":"run_tool","type":"tool_use"},{"id":"toolu_03","input":{"path":"main/caos-tools/boom"},"name":"run_tool","type":"tool_use"},{"id":"toolu_04","input":{"path":"main/caos-tools/hello","arguments":{"word":"banana","suffix":"-split"}},"name":"run_tool","type":"tool_use"}]'
mkdir -p /tmp/stub
printf '{"content":%s,"stop_reason":"tool_use"}' "$R1" > /tmp/stub/response-1.json
printf '{"content":[{"text":"tools done","type":"text"}],"stop_reason":"end_turn"}' \
  > /tmp/stub/response-2.json
start_stub /tmp/stub

new_llm_session ct "$STUB_PORT" "$ws"

stage "run the turn"
dispatch_turn "run the hello tool"
wait_turn || {
  echo "--- stub log" >&2; cat /tmp/stub/log >&2 || true
  fail "the turn never reached a terminal event"
}
echo "  turn $head" >&2
assistant_transcript=$(transcript_text "$head")
grep -qF 'tools done' <<<"$assistant_transcript" \
  || fail "terminal assistant event"

stage "nothing enumerates the tools: the declared list is tree-independent"
jq -r .system /tmp/stub/request-1.json > /tmp/system-prompt
jq -e '[.tools[].name] | index("run_tool") != null and index("tool_help") != null
        and index("hello") == null and index("boom") == null' \
  /tmp/stub/request-1.json >/dev/null \
  || fail "repository tools must be reached through tool_help/run_tool, not declared"
# The per-source-tree schema block is gone. Its absence is the whole point: with
# it, a session that gained a source tree re-keyed the prompt and grew it.
if grep -qF 'Repository tools for source tree' /tmp/system-prompt; then
  fail "the system prompt still enumerates a source tree's tools"
fi
if grep -qF 'Say hello from the tree.' /tmp/stub/request-1.json; then
  fail "a repository tool's doc reached the model without being asked for"
fi
# NOT ONCE, NONE. `bash` is `std/bash-tool`, reached as `caos-std/bash-tool`
# through run_tool like every other std tool, so nothing declares it -- and the
# fixture's own `bash` DIRECTORY must not be declared either, which is the
# property this counts. It read `= 1` while the step registered a built-in.
[ "$(grep -oF '"name":"bash"' /tmp/stub/request-1.json | wc -l)" = 0 ] \
  || fail "a tool named bash was declared; std tools and tree directories are reached by path"
if grep -qF 'impostor' /tmp/stub/request-1.json; then
  fail "the same-named directory's doc leaked into the declared tools"
fi
echo "  ok: tool_help + run_tool declared; no tool of the tree's own" >&2

stage "tool_help: doc and the @param contract after evaluation"
grep -qF 'Say hello from the tree.' /tmp/stub/request-2.json \
  || fail "tool_help did not carry the tool's description"
grep -qF 'word (required)' /tmp/stub/request-2.json \
  || fail "tool_help did not mark a bare @param name required"
grep -qF 'suffix (optional)' /tmp/stub/request-2.json \
  || fail "tool_help did not mark @param [name] optional"
grep -qF 'The word to echo.' /tmp/stub/request-2.json \
  || fail "tool_help dropped a @param's documentation"
# Whether a tool changes the tree is STATED, not left to an absent line: these
# fixtures declare no `@writer`, so they must be described as read-only.
grep -qF 'Read-only' /tmp/stub/request-2.json \
  || fail "tool_help did not say whether the tool changes the tree"
echo "  ok: word required, suffix optional, read-only stated, docs carried" >&2

stage "tool_help: invalid definitions and missing paths with sibling hints"
grep -qF 'binds no `--help`' /tmp/stub/request-2.json \
  || fail "an expression with no --help was not distinguished from a non-tool"
grep -qF 'no such path' /tmp/stub/request-2.json \
  || fail "a path that does not exist was not reported as such"
# Discovery is documentation, so a wrong path is the ordinary mistake: the
# siblings turn it into a self-correcting one instead of a round trip.
grep -qF 'Directories in caos-tools:' /tmp/stub/request-2.json \
  || fail "a bad tool path did not name the sibling directories"
echo "  ok: no-help, no-such-path, and the sibling listing" >&2

stage "@param: a bad call is an is_error result, not a worker error"
grep -qF 'hello needs a' /tmp/stub/request-2.json \
  || fail "a missing required arg was not reported back to the model"
echo "  ok: the bad call was answered in place" >&2

stage "a tool whose SUB-RUN dies is an is_error result, not a dead turn"
# The turn reaching round 2 at all is the assertion: before `run-then --catch`
# the failed sub-run errored the whole run, the session ref never moved,
# and the model never learned why. (The `tools done` check above already proved
# the turn completed — this proves it completed THROUGH the failure.)
[ -e /tmp/stub/request-2.json ] \
  || fail "the turn died on the failing tool instead of continuing"
grep -qF 'the `run_tool` tool failed to run' /tmp/stub/request-2.json \
  || fail "the sub-run failure was not reported back to the model"
# Two bad help paths, a missing required arg, and the dead sub-run.
errors=$(jq '[..|objects|select(.type? == "tool_result" and .is_error? == true)] | length' \
  /tmp/stub/request-2.json)
if [ "$errors" != 4 ]; then
  jq '..|objects|select(.type? == "tool_result")' /tmp/stub/request-2.json >&2
  fail "$errors error results, expected 4"
fi
grep -qF 'hello-from-tree-v1 word=banana-split' /tmp/stub/request-2.json \
  || fail "the good call after the failure lost its declared args"
pass caos-tools
