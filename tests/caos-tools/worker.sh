#!/bin/bash
# shellcheck disable=SC1091,SC2016,SC2034,SC2154
# tests/caos-tools — a WORKER test, in dev/worker-test (it needs git).
#
# Repository tools (SPEC "CaosTools"): a tool is any DIRECTORY whose
# `.caos-expr` binds the javadoc `help` (description as free text, `@param` tags
# as the parameters), addressed by PATH. Both calls evaluate the path to get
# the image. `tool_help` reads its help; `run_tool` validates arguments, curries
# them onto the image and runs it over the original source tree.
#
# NOTHING ENUMERATES THE TOOLS, and the first stage below asserts exactly that:
# the declared tool list holds `tool_help`/`run_tool` and no `hello`, and the
# system prompt carries no per-source-tree schema block. That is what makes the
# list tree-independent, so a session that gains a source tree mid-run
# neither re-keys the prompt nor grows it.
#
# Asserts, against the scripted stub LLM: description through `tool_help`
# (doc + required/optional params) and its two not-a-tool answers; invocation
# and same-turn dynamism — a bash edit to the tool changes a later call in the
# same queued batch — the `@param` contract: declared args reach the script at
# /cas/args/<name>, while a missing required arg comes back as an is_error
# tool_result WITHOUT a sub-run — and, at the other end of that spectrum, a tool
# whose sub-run DIES (no result at all) also coming back as an is_error
# tool_result, over an unchanged source tree, with the queued calls and turn
# carrying on.
#
# NOTHING HERE WAS EVER THE CLIENT'S. The tools run in workers, llm-step is a
# worker, and the client only curried the turn and blocked on it —
# std/llm-test/worker-common.sh does the first, and the next stage of this test
# runs when the turn has ended instead of the second.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

# In stages (worker-common.sh, "Scripted model and staged turns"): `start` runs
# the turn, and `check` reads what it did. The turn makes about 20 tool calls,
# each its own sub-run; no container waits on them.
llm_test_setup

case "$STAGE" in

start)
stage "stage the tooled source_tree"

# The image the fixture tools name. A tool is a DIRECTORY carrying a
# `.caos-expr` (SPEC, "CaosTools"), and that expression names the image it runs on
# — here by `:hash=`, because this fixture source tree holds no std to name by
# path. `--bash` is this TEST's mount, already evaluated to an image.
bash_img=$(caos hash /cas/args/bash)
# And std/bash-tool's image, for the fixture's own shell tool below: nothing
# registers it, so a shell is reached by path like any other tree tool.
bash_tool_img=$(caos hash /cas/args/bash-tool)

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
# A DECLARED WRITER: `@writer` in its help, a `{stdout, root, commit-message}`
# result, and `root` a TREE so the harness mints the commit — the shape almost
# every writer wants, where the tool never has to know what a commit is.
tool writer 'Add WRITER.md to the source tree.
@writer
@root' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
# `/cas/args/root` is the object at the path the call named: for a source tree,
# its commit, which `resolve` turns into the code tree.
caos resolve "$(caos hash /cas/args/root)" "" /cas/code
caos get -r /cas/code
rm -rf /tmp/w && mkdir -p /tmp/w
cp -RL /cas/code/. /tmp/w/
chmod -R u+w /tmp/w
printf 'written by the writer tool\n' > /tmp/w/WRITER.md
caos put /tmp/w /cas/newroot
rm -rf /tmp/wres && mkdir -p /tmp/wres
printf 'added WRITER.md\n' > /tmp/wres/stdout
printf 'writer: add WRITER.md\n' > /tmp/wres/commit-message
ln -s /cas/newroot /tmp/wres/root
caos put /tmp/wres /cas/out
EOF
# A writer that returns a COMMIT unrelated to the one it was given. `reconcile`
# ERRORS rather than conflicts on that, which would take the turn down, so the
# harness has to catch it first and say which two commits disagree.
tool orphan 'Return a commit that does not descend from its input.
@writer' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
rm -rf /tmp/o && mkdir -p /tmp/o
printf 'unrelated\n' > /tmp/o/x
caos put /tmp/o /cas/orphantree
{ printf 'tree %s\n' "$(caos hash /cas/orphantree)"
  printf 'author caos <t@t> 0 +0000\n'
  printf 'committer caos <t@t> 0 +0000\n'
  printf '\nunrelated\n'
} > /tmp/ocommit
caos put-commit /tmp/ocommit /cas/orphancommit
rm -rf /tmp/ores && mkdir -p /tmp/ores
printf 'tried to publish an unrelated commit\n' > /tmp/ores/out
ln -s /cas/orphancommit /tmp/ores/prop
caos put /tmp/ores /cas/out
EOF
# A `{tree}` PARAMETER: the model names a tree and the script gets the tree
# itself at /cas/args/<name>, not bytes naming it. Before declared arg types
# every agent-supplied arg was a literal, so a tool like this worked when run
# by hand and silently got an empty blob when an agent called it.
#
# It declares no `@root`: the tree it reads is the ARGUMENT, so binding the
# session's tree as well would only bloat its key.
tool countdir 'Count the files in a tree.
@param {tree} src The tree to count.' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
caos get -r /cas/args/src || { echo "src did not arrive as a tree" >&2; exit 1; }
n=$(find /cas/args/src -type f | wc -l)
printf 'files=%s\n' "$n" > /tmp/o
caos put /tmp/o /cas/out
EOF
# `@root` makes the input a PARAMETER, and a required one: the caller names the
# tree, and where the tool sits decides nothing. Reports its root's top-level
# names. `resolve` gives a tree either way: a source tree's root is its commit,
# a directory's is already a tree.
tool whichtree 'List the top level of the tree this runs over.
@root' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
caos resolve "$(caos hash /cas/args/root)" "" /cas/code
caos get /cas/code
names=$(cd /cas/code && ls -A | sort | tr '\n' ' ')
mkdir -p /tmp/res
printf 'saw: %s\n' "$names" > /tmp/res/stdout
caos put /tmp/res /cas/out
EOF
# A directory that is NOT a tool: its expression binds no `--help`. `tool_help`
# has to say so distinctly from "no such path", because the two have different
# fixes.
mkdir -p /tmp/ws/caos-tools/undocumented
cp /tmp/ws/caos-tools/hello/worker.sh /tmp/ws/caos-tools/undocumented/worker.sh
printf 'curry --base:hash=%s --worker1:@=worker.sh\n' "$bash_img" \
  > /tmp/ws/caos-tools/undocumented/.caos-expr

# THE SHELL, as a tool of the tree. std/bash-tool declares its own help
# (`@writer`, `@root`), so re-currying its image is the whole definition: a
# repository that wants a shell puts this one line somewhere and the model
# reaches it by path.
mkdir -p /tmp/ws/caos-tools/sh
printf 'curry --base:hash=%s\n' "$bash_tool_img" \
  > /tmp/ws/caos-tools/sh/.caos-expr

# An ancestor computes a tools/ directory absent from the stored source tree.
# The target's input must still be the ORIGINAL source tree, with this marker.
printf 'original-source' > /tmp/ws/input-marker
tool generated 'Generated tool.
@param word The supplied word.
@root' <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
# A source tree's root is its COMMIT; `resolve` gives the code tree of it.
caos resolve "$(caos hash /cas/args/root)" "" /cas/code
caos get /cas/code
caos get /cas/code/input-marker
caos get /cas/args/word
printf 'generated word=%s input=%s' "$(cat /cas/args/word)" \
  "$(cat /cas/code/input-marker)" > /tmp/o
mkdir -p /tmp/res
cp /tmp/o /tmp/res/stdout
caos put /tmp/res /cas/out
EOF
mkdir -p /tmp/ws/generator/templates
mv /tmp/ws/caos-tools/generated /tmp/ws/generator/templates/hello
cat > /tmp/ws/generator/generate.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
caos get /cas/args/in
caos get /cas/args/in/templates
mkdir -p /tmp/generated
ln -s /cas/args/in/templates /tmp/generated/tools
caos put /tmp/generated /cas/out
EOF
printf 'run --base:hash=%s --worker1:@=generate.sh --in:@=.\n' "$bash_img" \
  > /tmp/ws/generator/.caos-expr

ws=$(publish_tree /tmp/ws /cas/ws "publishing the tooled source_tree")

stage "script the stub LLM (describe; edit; bad call; dead sub-run; good; write)"
# All calls share one response and run in order. `tool_help` comes first,
# because that is the order a model works in with nothing listing the tools:
# describe the path, then run it. The missing arg must be answered in place, and
# the dead sub-run must preserve the bash-edited source tree, so the final valid
# hello call can still run the v2 script.
R1='[{"id":"generated-help","input":{"path":"main/generator/tools/hello"},"name":"tool_help","type":"tool_use"},{"id":"generated-run","input":{"path":"main/generator/tools/hello","arguments":{"root":"main","word":"supplied"}},"name":"run_tool","type":"tool_use"},{"id":"generated-missing","input":{"path":"main/generator/tools/missing"},"name":"tool_help","type":"tool_use"},{"id":"toolu_00","input":{"path":"main/caos-tools/hello"},"name":"tool_help","type":"tool_use"},{"id":"toolu_00b","input":{"path":"main/caos-tools/undocumented"},"name":"tool_help","type":"tool_use"},{"id":"toolu_00c","input":{"path":"main/caos-tools/nope"},"name":"tool_help","type":"tool_use"},{"id":"toolu_01","input":{"arguments":{"root":"main","cmd":"sed -i s/v1/v2/ caos-tools/hello/worker.sh","paths":["caos-tools/hello/worker.sh"]},"path":"main/caos-tools/sh"},"name":"run_tool","type":"tool_use"},{"id":"toolu_02","input":{"path":"main/caos-tools/hello"},"name":"run_tool","type":"tool_use"},{"id":"toolu_03","input":{"path":"main/caos-tools/boom"},"name":"run_tool","type":"tool_use"},{"id":"toolu_04","input":{"path":"main/caos-tools/hello","arguments":{"word":"banana","suffix":"-split"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_05","input":{"path":"main/caos-tools/writer"},"name":"tool_help","type":"tool_use"},{"id":"toolu_06","input":{"path":"main/caos-tools/writer","arguments":{"root":"main"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_07","input":{"path":"main/caos-tools/orphan"},"name":"run_tool","type":"tool_use"},{"id":"toolu_08","input":{"path":"main/caos-tools/hello","arguments":{"word":"banana","suffix":"-split"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_09","input":{"path":"main/caos-tools/countdir","arguments":{"src":"main/caos-tools/hello"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_10","input":{"path":"main/caos-tools/countdir","arguments":{"src":"main/nope"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_11","input":{"path":"main/caos-tools/whichtree","arguments":{"root":"main"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_12","input":{"path":"main/caos-tools/whichtree","arguments":{"root":"main/caos-tools/hello"}},"name":"run_tool","type":"tool_use"},{"id":"toolu_13","input":{"path":"main/caos-tools/whichtree"},"name":"tool_help","type":"tool_use"},{"id":"toolu_14","input":{"path":"main/caos-tools/whichtree"},"name":"run_tool","type":"tool_use"}]'
mkdir -p /tmp/stub
printf '{"content":%s,"stop_reason":"tool_use"}' "$R1" > /tmp/stub/response-1.json
printf '{"content":[{"text":"tools done","type":"text"}],"stop_reason":"end_turn"}' \
  > /tmp/stub/response-2.json
scripted_model ct /tmp/stub

new_llm_session ct scripted "$ws"

stage "run the turn"
admit_turn "run the hello tool"
turn_then check
;;

check)
resume_session
model_requests /tmp/stub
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
# Eight: the two bad `tool_help` paths, the missing required arg, the dead
# sub-run, the writer whose commit does not descend from its input, the
# `{tree}` argument naming a path that is not there, and the `@root` tool
# called with no root. Every
# one is a value the model can read, not a dead turn.
#
# On a mismatch this DUMPS EVERY tool_result, because the count alone says only
# that something changed -- not which call, and not why.
errors=$(grep -oF '"is_error":true' /tmp/stub/request-2.json | wc -l)
if [ "$errors" != 8 ]; then
  echo "--- $errors is_error blocks, expected 8. Every tool_result:" >&2
  jq -r '..|objects|select(.type=="tool_result")
         | "  \(.tool_use_id) is_error=\(.is_error // false): \((.content[0].text // "")[0:300])"' \
    /tmp/stub/request-2.json >&2 || true
  fail "the tool_help, validation, sub-run and ancestry failures were not all is_error"
fi
# The good call is after both failures in the same queue. Its result proves
# that the queue continued, the bash edit survived the failed sub-run, and the
# declared args reached the script at /cas/args/<name>.
grep -qF 'hello-from-tree-v2 word=banana-split' /tmp/stub/request-2.json \
  || fail "the queued tool lost its args or the edited source_tree"
$TOOL tools --repo /tmp/repo --head "$head" > /tmp/caos-tools.records
# toolu_04 (the good `hello`) ran on the source commit the bash edit left, and
# the writer (toolu_06) built its commit DIRECTLY on that one: hello is
# read-only, so nothing moved the tree between them. That is the queue
# continuing on one tree, which is what this ever meant.
#
# By ancestry, not by comparing the two calls' input commits: a `@root` tool's
# input is the session it was started from, hello's is the source tree its
# path selected, so the two are never the same object.
hello_input=$(jq -r 'select(.id == "toolu_04") | .input_commit' /tmp/caos-tools.records)
assert_oid "$hello_input" "the source commit the queued hello call ran on"
jq -e 'select(.id == "toolu_04") | .task != null' /tmp/caos-tools.records >/dev/null \
  || fail "the queued hello call was never dispatched"
final_source_tree=$(source_tree_commit "$head")
fetch_code "$final_source_tree" "fetching final source_tree"
[ "$(git rev-parse "$final_source_tree^")" = "$hello_input" ] \
  || fail "the writer did not build on the commit the queued hello ran on: $(git rev-parse "$final_source_tree^") vs $hello_input"
case "$(git show "$final_source_tree:caos-tools/hello/worker.sh")" in
  *hello-from-tree-v2*) ;;
  *) fail "the failed sub-run lost the earlier source_tree edit" ;;
esac
echo "  ok: the dead sub-run came back as a value and the queued tool still ran" >&2

stage "a DECLARED writer changes the source tree; a reader cannot"
# `@writer` is the whole difference. `hello` ran twice above and returned a
# blob; the source tree moved only for the tool that declared itself a writer.
grep -qF 'Writes: proposes a change' /tmp/stub/request-2.json \
  || fail "tool_help did not describe the writer as one"
grep -qF 'added WRITER.md' /tmp/stub/request-2.json \
  || fail "the writer's out entry did not reach the model"
case "$(git show "$final_source_tree:WRITER.md" 2>&1)" in
  *"written by the writer tool"*) ;;
  *) fail "the writer's proposal was not applied to the source tree" ;;
esac
# It built on the bash edit rather than replacing the tree it was handed.
case "$(git show "$final_source_tree:caos-tools/hello/worker.sh")" in
  *hello-from-tree-v2*) ;;
  *) fail "the writer's proposal discarded the earlier edit" ;;
esac
# The tool's own `message` became the commit message. Without it the mint falls
# back to the tool path, which is why source history was a column of identical
# one-word messages.
[ "$(git log -1 --format=%s "$final_source_tree")" = "writer: add WRITER.md" ] \
  || fail "the writer's message did not become the commit message: $(git log -1 --format=%s "$final_source_tree")"
echo "  ok: WRITER.md applied over the edit, with the tool's commit message" >&2

stage "a tool that declares no @root does not key on the tree"
# toolu_04 and toolu_08 are the SAME hello call with the SAME arguments, and
# the writer moved the source tree between them. hello declares no `@root`, so
# no tree is in its ArgTree and both calls form one identical task --
# which is the whole point: `caos-test-result`, whose input is a hash, used to
# carry the entire source tree and so could never hit the memo twice.
first=$(jq -r 'select(.id == "toolu_04") | .task' /tmp/caos-tools.records)
again=$(jq -r 'select(.id == "toolu_08") | .task' /tmp/caos-tools.records)
assert_oid "$first" "the first hello task"
[ "$first" = "$again" ] \
  || fail "hello re-keyed across a tree change it never reads: $first vs $again"
# And their input commits DID differ, so the tree really did move underneath.
[ "$(jq -r 'select(.id == "toolu_04") | .input_commit' /tmp/caos-tools.records)" \
  != "$(jq -r 'select(.id == "toolu_08") | .input_commit' /tmp/caos-tools.records)" ] \
  || fail "the writer did not move the tree, so this proves nothing"
# The writer, which declares `@root`, keys on the object at its root by
# construction: its task carries one and hello's does not.
echo "  ok: one task for both calls, across a real tree change" >&2

stage "a {tree} argument arrives as a tree, named by a session path"
# hello's directory holds exactly worker.sh and .caos-expr, and a `.caos-expr`
# is NOT stripped here: nothing is being evaluated, the tree is just read.
grep -qF 'files=2' /tmp/stub/request-2.json \
  || fail "the {tree} argument did not arrive as a readable tree"
# A path that resolves to nothing is the model's mistake, named as such.
grep -qF 'no such path: main/nope' /tmp/stub/request-2.json \
  || fail "a bad {tree} path was not reported to the model"
echo "  ok: a path became a tree; a bad path became a value" >&2

stage "a @root tool runs over the tree the caller names, never the one it sits in"
# Asserted by CONTENT, not by the exact listing: `input-marker` sits only at
# the source tree's root and `worker.sh` only inside a tool directory, so each
# names its tree unambiguously however the rest of the tree drifts.
#
# toolu_11 names the source tree the tool happens to sit in.
whole=$(jq -r '..|objects|select(.tool_use_id=="toolu_11")|.content[0].text' \
  /tmp/stub/request-2.json)
case "$whole" in
  *input-marker*) ;;
  *) fail "root=main was not the source tree: $whole" ;;
esac
# toolu_12 names another tree, and that is the one the script reads. This is
# what a session-generated caos-build needs: a tool sitting in one place,
# run over a source tree somewhere else entirely.
narrowed=$(jq -r '..|objects|select(.tool_use_id=="toolu_12")|.content[0].text' \
  /tmp/stub/request-2.json)
case "$narrowed" in
  *worker.sh*) ;;
  *) fail "the root argument did not choose the tool's input: $narrowed" ;;
esac
case "$narrowed" in
  *input-marker*) fail "a root inside the source tree still saw all of it" ;;
esac
# toolu_14 names nothing and is refused: the tool sitting in `main` does not
# make `main` its root.
unnamed=$(jq -r '..|objects|select(.tool_use_id=="toolu_14")|.content[0].text' \
  /tmp/stub/request-2.json)
case "$unnamed" in
  *'needs a "root" argument'*) ;;
  *) fail "a @root tool called with no root was not refused for it: $unnamed" ;;
esac
# And it is DISCOVERABLE: tool_help lists it, so nothing has to be told.
grep -qF 'root (required)' /tmp/stub/request-2.json \
  || fail "tool_help did not offer root as a required parameter"
echo "  ok: the named tree, a tree inside it, and root listed" >&2

stage "a writer's commit must descend from the one it was given"
grep -qF 'does not descend from the commit it was given' /tmp/stub/request-2.json \
  || fail "an unrelated proposal commit was not reported to the model"
# And it did not land: reconcile would have ERRORED on it, taking the turn.
if git show "$final_source_tree:x" >/dev/null 2>&1; then
  fail "the unrelated commit was applied to the source tree"
fi
echo "  ok: the orphan commit was refused as a value, naming both commits" >&2

stage "generated tools use ancestor evaluation and preserve the original input"
grep -qF 'Generated tool.' /tmp/stub/request-2.json \
  || fail "help did not describe the evaluated generated tool"
grep -qF 'generated word=supplied input=original-source' /tmp/stub/request-2.json \
  || fail "generated invocation lost its arguments or original source input"
grep -qF 'main/generator/tools/missing' /tmp/stub/request-2.json \
  || fail "missing generated path did not produce a useful error"
pass caos-tools
;;

*) fail "unknown stage $STAGE" ;;
esac
