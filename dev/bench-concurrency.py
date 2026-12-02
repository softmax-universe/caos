#!/usr/bin/env python3
"""Opt-in standalone release-server benchmark; never part of the test suite.

Usage: python3 dev/bench-concurrency.py --binary rust/target/release/server \
  --out "$TMPDIR/bounds-after"
Runs only on localhost, each server limited to 16 GiB address space, no cores.
64 partial headers, then 128 complete headers with stalled bodies. Use
--header-count 2000 --scenarios headers for pre-admission exhaustion:
tiny_http creates threads before admission. Bodies streamed, not buffered.
Each scenario has a fresh repo/server; all are killed on exit. A live PID is
not proof of service: inspect probe_statuses and server.log after exhaustion.
Memory is sampled until the client disconnects, not after deferred body drains.
"""
import argparse
import json
import os
from pathlib import Path
import resource
import select
import socket
import subprocess
import time


def status(pid):
    try:
        fields = dict(line.split(":", 1) for line in Path(f"/proc/{pid}/status").read_text().splitlines() if ":" in line)
        return {k: int(fields.get(k, "0").split()[0]) for k in ("Threads", "VmRSS", "VmSize")}
    except (FileNotFoundError, ProcessLookupError):
        return {}


def limits():
    resource.setrlimit(resource.RLIMIT_AS, (16 << 30, 16 << 30))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def connect(port):
    return socket.create_connection(("127.0.0.1", port), timeout=.25)


def probe(port):
    start = time.monotonic()
    try:
        with connect(port) as sock:
            sock.sendall(b"GET /object/0000000000000000000000000000000000000000 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            response = sock.recv(4096)
        return (time.monotonic() - start) * 1000, response.split(b"\r\n")[0].decode()
    except OSError as exc:
        return (time.monotonic() - start) * 1000, type(exc).__name__


def run(binary, out, scenario, header_count=64):
    directory = out / scenario
    directory.mkdir(parents=True, exist_ok=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = dict(os.environ, SERVER_ADDR=f"127.0.0.1:{port}", CAOS_GIT_DIR=str(directory / "git"), CAOS_SECRETS_GIT_DIR=str(directory / "secrets.git"), CAOS_REDIS_ADDR="127.0.0.1:1", CAOS_MAX_CONNECTIONS="32", TMPDIR=str(directory))
    sockets = []
    log = (directory / "server.log").open("w")
    proc = subprocess.Popen([str(binary)], env=env, stdout=log, stderr=log, preexec_fn=limits)
    result = {"scenario": scenario, "pid": proc.pid, "address_space_limit_gib": 16}
    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError("server failed startup")
            try:
                with connect(port):
                    break
            except OSError:
                time.sleep(.05)
        result["baseline"] = status(proc.pid)
        if scenario in ("headers", "slow-body"):
            count = header_count if scenario == "headers" else 128
            result["requested_connections"] = count
            responses = []
            peak = status(proc.pid)
            for _ in range(count):
                try:
                    sock = connect(port)
                    sock.sendall(b"POST /runner/result HTTP/1.1\r\nHost: localhost\r\n" + (b"X-Slow: " if scenario == "headers" else b"Transfer-Encoding: chunked\r\n\r\n4000\r\nx"))
                    sock.setblocking(False)
                    sockets.append(sock)
                    time.sleep(.005)
                    current = status(proc.pid)
                    peak = {k: max(peak.get(k, 0), current.get(k, 0)) for k in ("Threads", "VmRSS", "VmSize")}
                except OSError:
                    break
            time.sleep(.2)
            result.update(opened=len(sockets), peak=peak, held=status(proc.pid))
            for sock in sockets:
                try:
                    reply = sock.recv(1024)
                    if reply:
                        responses.append(reply.split(b"\r\n")[0].decode())
                except OSError:
                    pass
            samples = [probe(port) for _ in range(100)]
            times = sorted(t for t, _ in samples)
            result.update(responses=responses, probe_statuses={s: sum(x == s for _, x in samples) for _, s in samples}, p50_ms=times[49], p99_ms=times[98])
        else:
            sock = connect(port)
            sockets.append(sock)
            total = 1 << 30
            sock.sendall(f"POST /runner/result HTTP/1.1\r\nHost: localhost\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n".encode())
            sock.setblocking(False)
            chunk = b"x" * (1 << 20)
            sent, first_ms, reply = 0, None, b""
            start = time.monotonic()
            peak = status(proc.pid)
            while time.monotonic() - start < 20 and proc.poll() is None:
                readable, writable, _ = select.select([sock], [sock] if sent < total else [], [], .01)
                if readable:
                    try:
                        data = sock.recv(65536)
                    except ConnectionResetError:
                        break
                    if not data:
                        break
                    reply += data
                    if first_ms is None:
                        first_ms = (time.monotonic() - start) * 1000
                if writable:
                    try:
                        sent += sock.send(chunk[:min(len(chunk), total-sent)])
                    except (BrokenPipeError, ConnectionResetError):
                        break
                current = status(proc.pid)
                peak = {k: max(peak.get(k, 0), current.get(k, 0)) for k in ("Threads", "VmRSS", "VmSize")}
            result.update(bytes_sent=sent, first_response_ms=first_ms, elapsed_ms=(time.monotonic()-start)*1000, response=reply[:1024].decode(errors="replace"), peak=peak)
        result["alive"] = proc.poll() is None
        result["exit_code"] = proc.poll()
    finally:
        for sock in sockets:
            sock.close()
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        log.close()
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--header-count", type=int, default=64)
    parser.add_argument("--scenarios", nargs="+", choices=("headers", "slow-body", "body-1gib"), default=("headers", "slow-body", "body-1gib"))
    args = parser.parse_args()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    results = []
    for scenario in args.scenarios:
        result = run(args.binary.resolve(), args.out, scenario, args.header_count)
        results.append(result)
        print(json.dumps(result), flush=True)
        (args.out / "results.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
