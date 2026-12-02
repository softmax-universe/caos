"""Hermes-side equivalent of caos's Claude Code hooks (see rust/crates/caos-cli/MCP.md).

Three events, three jobs, matching serve.rs/mod.rs exactly:

1. pre_tool_call -- the PreToolUse job. serve.rs declares caos_session,
   caos_tool_use_id, caos_prompt_id as optional string properties on every
   tool's schema ("Supplied automatically by the caos PreToolUse hook; do
   not set it.") and *requires* caos_session to attribute a call to a
   session (serve.rs:968, "the PreToolUse hook that supplies it is
   not installed"). This hook merges them into the call's args directly in
   Python -- no subprocess, no git/server contact, exactly what
   on_pre_tool_use() in mod.rs does for Claude Code, just without needing to
   shell out to `caos mcp hook` for this one event.

2. pre_llm_call -- the UserPromptSubmit job. Only the Rust binary can create
   or extend a caos session (git transitions live in the client, not
   here), so this shells out to `caos mcp hook` with a payload shaped like
   Claude Code's own UserPromptSubmit hook event. Fires once per turn,
   before the tool loop -- the same ordering guarantee
   rust/crates/caos-cli/src/mcp/mod.rs's wait_for_session() tolerates a
   near-miss on (serve.rs: "the first tool call can beat it"). On the turn
   that creates the session it also injects the session's
   AGENTS.md (`--agents-md`), which Hermes would otherwise read from the
   gateway's launch directory.

3. post_llm_call -- the Stop job. Same subprocess shape, firing once per
   turn after a *successful* turn.

4. transform_llm_output -- what Claude Code shows from UserPromptSubmit's
   `systemMessage`: the session's ref, on the turn that created or
   forked it. Hermes has no user-only channel, so it becomes the last line of
   that turn's reply, which the model also sees in later turns.

Deliberately NOT wired for v1: StopFailure. post_llm_call does not fire on
an interrupted/errored turn, and Hermes has no exact equivalent hook in the
current catalog. This is a known gap, not a silent one -- but it is also
not a correctness gap: std/llm-step/src/settle.rs's `settle()`
already exists specifically to close a request a dead session left open
(cancelled calls, interrupted request) the next time anything forks/resumes
that session. A Hermes crash mid-turn behaves exactly like a killed
Claude Code process did before StopFailure existed -- a slightly messier
log, not a stuck or corrupted one.

CAOS_BIN / the --llm-step locator: resolved by scripts/caos-mcp-launch for the
MCP server itself; this plugin shells out to the SAME binary with `mcp hook`
instead of `mcp serve`, so it needs to find it the same way. See the
_caos_bin() TODO below -- this currently assumes the MCP server has already
been launched at least once in this session (so CAOS_BIN or
result/bin/caos exists); it does not independently trigger a nix build.
"""

from __future__ import annotations

import json
import logging
import os
import subprocess
import threading
import time

from pathlib import Path
from typing import Any, Optional

from dotenv import dotenv_values

logger = logging.getLogger(__name__)
_REF_TTL = 60.0
_ref_cache: dict[tuple[str, str], tuple[float, Optional[str]]] = {}
_ref_lock = threading.Lock()


def _remote_sha(server: str, ref: str) -> Optional[str]:
    # Cache misses too: a server without a dev ref must not be probed per hook.
    # Hold the lock across the bounded probe so concurrent sessions single-flight.
    with _ref_lock:
        key = (server, ref)
        cached = _ref_cache.get(key)
        if cached and time.monotonic() - cached[0] < _REF_TTL:
            return cached[1]
        sha = None
        try:
            result = subprocess.run(
                ["git", "ls-remote", server, ref], capture_output=True,
                text=True, timeout=10, check=False,
            )
            if result.returncode == 0 and result.stdout.strip():
                sha = result.stdout.split()[0]
        except (OSError, subprocess.SubprocessError):
            logger.warning("caos ref resolution failed", exc_info=True)
        # Bound memory even if a long-lived gateway changes servers repeatedly.
        now = time.monotonic()
        for old_key, (at, _) in list(_ref_cache.items()):
            if now - at >= _REF_TTL:
                del _ref_cache[old_key]
        _ref_cache[key] = (now, sha)
        return sha


_HERE = Path(__file__).resolve().parent
# AT RUNTIME this is the INSTALLED profile's own root
# (~/.hermes/profiles/<name>/, or /state/hermes/profiles/<name>/ in the
# bundled stack) -- `hermes profile install` copies a plugin's whole
# directory under profiles/<name>/plugins/<name>/, two levels below. Only in
# an un-installed, hand-run-from-source Desktop profile does this instead
# land on the source tree's integrations/hermes/.
_DIST_ROOT = _HERE.parent.parent
_REPO_ROOT = _DIST_ROOT.parent.parent  # the caos checkout, when this IS one


def _read_profile_env() -> dict[str, str]:
    """The vars `scripts/caos-mcp-launch` gets (CAOS_BIN,
    CAOS_MCP_DEFAULT_SERVER, ...), read directly from the profile's `.env`
    file rather than from this process's OWN environment.

    THIS PROCESS NEVER HAS THEM. Hermes passes them to the MCP SERVER
    subprocess via config.yaml's `${VAR}` substitution at spawn time, but
    this plugin's hooks run IN-PROCESS inside `hermes serve` itself, which
    never gets them -- confirmed directly: `hermes serve`'s own
    `/proc/<pid>/environ` carries none of CAOS_BIN, CAOS_LLM_STEP_REV,
    CAOS_MCP_DEFAULT_SERVER, CAOS_REPO, CAOS_HERMES_DIST_DIR. Before this,
    `_caos_bin()` always returned None here (the `_REPO_ROOT/result/bin/caos`
    fallback never existing in a bundled deploy either), so `_run_hook` was a
    silent no-op for EVERY UserPromptSubmit/Stop call -- no session was
    ever created, which is why the overview reported having none.
    `_DIST_ROOT` is the installed profile's own directory (see above), the
    same place `.env` lives, so read it from there instead.
    """
    path = _DIST_ROOT / ".env"
    values: dict[str, str] = {}
    try:
        values = {k: v for k, v in dotenv_values(path).items() if v is not None}
    except OSError:
        pass
    return values


def _env(name: str, profile_env: dict[str, str]) -> Optional[str]:
    """A var from the profile's `.env` first, then this process's own
    environment -- the latter covers a hand-run, never-`install`ed Desktop
    profile, which has no `.env` to read and gets these from its shell
    instead."""
    return profile_env.get(name) or os.environ.get(name)


def _caos_bin(profile_env: dict[str, str]) -> Optional[str]:
    """Same resolution order as scripts/caos-mcp-launch, read-only (no nix build
    triggered here -- if the MCP server hasn't been started yet in this
    profile, there is nothing to hook into regardless)."""
    env_bin = _env("CAOS_BIN", profile_env)
    if env_bin and not _unsubstituted(env_bin) and os.access(env_bin, os.X_OK):
        return env_bin
    candidate = _REPO_ROOT / "result" / "bin" / "caos"
    if candidate.is_file() and os.access(candidate, os.X_OK):
        return str(candidate)
    return None


def _unsubstituted(value: Optional[str]) -> bool:
    """Hermes's config.yaml ${VAR} substitution leaves an optional var that's
    absent from the installed profile's .env as the literal, unexpanded text
    "${VAR_NAME}" rather than an empty string -- confirmed directly via
    scripts/caos-mcp-launch hitting this for CAOS_LLM_STEP_REV. Catch the
    same shape here.
    (Reading `.env` directly, as `_read_profile_env` now does, mostly avoids
    this -- an UNSET var is simply absent from the dict -- but a line that
    HAS been written with the literal substitution placeholder as its value
    could still carry this shape, so keep the guard.)"""
    return value is not None and value.startswith("${") and value.endswith("}")


def _dev_sha(profile_env: dict[str, str]) -> Optional[str]:
    """Same refs/caos/dev probe `scripts/caos-mcp-launch` does, and for the
    same reason -- see that script's comment. Kept in sync by hand; if one
    changes, change the other."""
    server = _env("CAOS_MCP_DEFAULT_SERVER", profile_env)
    if not server or _unsubstituted(server):
        return None
    return _remote_sha(server, "refs/caos/dev")


def _session_sha() -> Optional[str]:
    return _remote_sha("https://github.com/softmax-universe/caos-session", "main")


def _llm_step_arg(profile_env: dict[str, str]) -> Optional[str]:
    """Same rewrite scripts/caos-mcp-launch applies, and for the same reason:
    `--llm-step:@=std/llm-step` is a path in a checkout, which `caos mcp` does not read;
    this rewrite names the step by locator instead. `None` when no locator can be
    resolved, and the hook then does nothing.

    PREFERS the server's own refs/caos/dev (`_dev_sha`), same as
    caos-mcp-launch and for the identical reason: it is the one locator that
    matches what THIS stack's seeded core actually answers for, uncommitted
    changes included, with no second version to keep in sync.

    DEFAULT, otherwise: softmax-universe/caos-session's current main tip -- the
    SAME tree a real Claude Code session reads its own pin from (its
    `caos-std/` mount, per that repo's root `.caos-expr` +
    `std/flake-input-loader`), via `:@@=`'s own evaluation of
    caos-session's `.caos-expr` chain -- no local checkout needed, since
    `:@@=` is "exactly right for an image locator" like this one
    (session_base.rs's own words; it was only wrong for THAT module's
    different purpose, resolving a session's raw content commit, not
    an image). No CAOS_LLM_STEP_REV/CAOS_REPO fallback anymore -- those
    were the only options for a deploy with no refs/caos/dev to ask, and a
    bundled gateway deploy never has either set, so this always fell
    through to the bare local form below and failed to resolve: the exact
    bug this default replaces.
    """
    dev_sha = _dev_sha(profile_env)
    if dev_sha:
        return f"--llm-step:@@=git+caos://local?rev={dev_sha}&dir=std/llm-step"
    session_sha = _session_sha()
    if session_sha:
        return (
            "--llm-step:@@=github:softmax-universe/caos-session"
            f"?rev={session_sha}&dir=caos-std/llm-step"
        )
    return None


def _base_args() -> list[str]:
    """What a NEW session starts from, as `--base:@@=<locator>`:
    softmax-universe/caos-session at its current main tip. `caos mcp` reads no
    checkout, so the server fetches this commit itself; a prompt can still
    name another with a leading `/caos-session-start-from <locator>` line."""
    session_sha = _session_sha()
    if session_sha:
        return [f"--base:@@=github:softmax-universe/caos-session?rev={session_sha}"]
    return []


def _run_hook(payload: dict[str, Any]) -> Optional[dict[str, Any]]:
    """POST one hook payload to `caos mcp hook`, Claude-Code-shaped. Returns the
    parsed stdout JSON (a systemMessage or hookSpecificOutput envelope) on
    success, or None on any failure -- hooks are fail-open by design here;
    losing the durable-log recording for one turn is recoverable (see
    module docstring), blocking the user's turn on it is not."""
    profile_env = _read_profile_env()
    bin_path = _caos_bin(profile_env)
    if bin_path is None:
        return None
    step = _llm_step_arg(profile_env)
    if step is None:
        return None
    # The server is an ARGUMENT: this process (`hermes serve`) never has
    # CAOS_MCP_DEFAULT_SERVER in its own environment (see `_read_profile_env`'s
    # docstring), so it is read from the profile and passed by name.
    server = _env("CAOS_MCP_DEFAULT_SERVER", profile_env)
    if not server or _unsubstituted(server):
        return None
    # The hook runs the step that creates the session, so it presents the
    # same reader keys as the tool server, from the same place.
    readers = _env("CAOS_SECRET_READERS", profile_env)
    reader_args = [] if not readers or _unsubstituted(readers) else [f"--secret-readers={readers}"]
    try:
        result = subprocess.run(
            [
                bin_path,
                # The client's global flag: it goes before `mcp`.
                f"--server={server}",
                "mcp",
                "hook",
                step,
                *_base_args(),
                # Hermes reads AGENTS.md from where `hermes serve` was started,
                # which is not the session; the hook hands over the
                # session's own with the prompt that creates it.
                "--agents-md",
                *reader_args,
            ],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            timeout=300,
            check=False,
        )
    except Exception as exc:
        logger.warning("caos hook failed; stderr: %s", getattr(exc, "stderr", "") or "", exc_info=True)
        return None
    if result.returncode != 0:
        logger.warning("caos hook exited %s: %s", result.returncode, result.stderr.strip())
    if result.returncode not in (0, 2):
        # Non-2 non-zero is a real crash; 2 is "blocked, reason on stderr" for
        # UserPromptSubmit/PreToolUse specifically (mod.rs's hook()) -- neither
        # should take the user's turn down over caos bookkeeping.
        return None
    out = (result.stdout or "").strip()
    if not out:
        return None
    try:
        answer = json.loads(out)
    except json.JSONDecodeError:
        logger.warning("caos hook returned invalid JSON; stderr: %s", result.stderr.strip())
        return None
    if not isinstance(answer, dict):
        logger.warning("caos hook returned a non-object JSON response; stderr: %s", result.stderr.strip())
        return None
    return answer


def on_pre_tool_call(
    tool_name: str = "",
    args: Optional[dict[str, Any]] = None,
    session_id: str = "",
    tool_call_id: str = "",
    turn_id: str = "",
    **_kwargs: Any,
) -> Optional[dict[str, Any]]:
    # Hermes's MCP tool naming (tools/mcp_tool_schema.py's mcp_prefixed_tool_name):
    # mcp__{server_name}__{tool_name}, double underscores, same convention
    # Claude Code uses. "caos" is this distribution's server name
    # (config.yaml's mcp_servers.caos).
    if not tool_name.startswith("mcp__caos__"):
        return None
    injected: dict[str, Any] = {"caos_session": session_id}
    if tool_call_id:
        injected["caos_tool_use_id"] = tool_call_id
    if turn_id:
        injected["caos_prompt_id"] = turn_id
    return {"action": "modify", "args": injected}


def on_pre_llm_call(
    session_id: str = "",
    user_message: str = "",
    is_first_turn: bool = False,
    **_kwargs: Any,
) -> Optional[dict[str, Any]]:
    # Drop state from a prior interrupted turn before attempting the next one.
    _pending_refs.pop(session_id, None)
    _appended.pop(session_id, None)
    if not user_message.strip():
        return None
    answer = _run_hook(
        {
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": user_message,
        }
    )
    # The session's ref, on the prompt that created or forked it. Claude
    # Code shows this `systemMessage` to the user; Hermes has no such channel,
    # so it is appended to the reply (on_transform_llm_output).
    ref = (answer or {}).get("systemMessage")
    # The session's AGENTS.md, on the prompt that created it. Hermes
    # appends it to this turn's user message and replays it on later turns.
    context = ((answer or {}).get("hookSpecificOutput") or {}).get("additionalContext")
    if ref:
        _pending_refs[session_id] = ref
    if context:
        return {"context": context}
    return None


# A ref waiting for the session's next reply, and what was appended to it. The
# ref waits for a reply with text: transform_llm_output does not fire on an
# empty one.
_pending_refs: dict[str, str] = {}
_appended: dict[str, str] = {}


def on_transform_llm_output(
    response_text: str = "",
    session_id: str = "",
    **_kwargs: Any,
) -> Optional[str]:
    try:
        ref = _pending_refs.get(session_id)
        if not ref:
            return None
        suffix = f"\n\n{ref}"
        response = response_text + suffix
        _appended[session_id] = suffix
        return response
    finally:
        _pending_refs.pop(session_id, None)


def on_post_llm_call(
    session_id: str = "",
    assistant_response: str = "",
    **_kwargs: Any,
) -> None:
    # Hermes hands over the transformed reply; the ref is not the model's words,
    # so the session records the reply without it.
    try:
        suffix = _appended.get(session_id, "")
        if suffix and assistant_response.endswith(suffix):
            assistant_response = assistant_response[: -len(suffix)]
        _run_hook(
            {
                "hook_event_name": "Stop",
                "session_id": session_id,
                "last_assistant_message": assistant_response,
            }
        )
    finally:
        _appended.pop(session_id, None)
        _pending_refs.pop(session_id, None)
    return None


def register(ctx) -> None:
    ctx.register_hook("pre_tool_call", on_pre_tool_call)
    ctx.register_hook("pre_llm_call", on_pre_llm_call)
    ctx.register_hook("transform_llm_output", on_transform_llm_output)
    ctx.register_hook("post_llm_call", on_post_llm_call)
