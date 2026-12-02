"""Measure 200 fresh TCP requests through pin; emit timings and QUIC dial count.

Usage: python3 bench_pin.py PATH_TO_PIN_BENCHMARK_SERVER PATH_TO_IROH_VHOST
Both binaries must be release builds. See BENCHMARKS.md for baseline setup.
"""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def main():
    server_binary, vhost_binary = map(os.path.abspath, sys.argv[1:3])
    env = os.environ.copy()
    for key in ("IROH_VHOST_PIN_PER_CONNECTION", "IROH_VHOST_RELAY_ONLY"):
        env.pop(key, None)
    with tempfile.TemporaryDirectory(prefix="iroh-pin-bench-") as directory:
        directory = Path(directory)
        with (directory / "server.log").open("w+") as log:
            server = subprocess.Popen([server_binary], stdout=subprocess.PIPE,
                                      stderr=log, text=True, env=env)
            pin = None
            try:
                ticket = server.stdout.readline().strip()
                assert ticket.startswith("endpoint"), ticket
                ticket_file = directory / "ticket"
                ticket_file.write_text(ticket + "\n")
                with socket.socket() as reserve:
                    reserve.bind(("127.0.0.1", 0))
                    port = reserve.getsockname()[1]
                pin = subprocess.Popen([vhost_binary, "pin", f"127.0.0.1:{port}={ticket_file}"],
                                       stderr=subprocess.PIPE, text=True, env=env)
                ready = pin.stderr.readline()
                assert " -> " in ready, ready
                samples = []
                total_start = time.perf_counter()
                for _ in range(200):
                    start = time.perf_counter()
                    with socket.create_connection(("127.0.0.1", port), timeout=30) as tcp:
                        tcp.sendall(b"GET / HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n")
                        tcp.shutdown(socket.SHUT_WR)
                        response = bytearray()
                        while data := tcp.recv(4096):
                            response.extend(data)
                    samples.append((time.perf_counter() - start) * 1000)
                    assert response.startswith(b"HTTP/1.1 200 OK\r\n"), response
                    assert response.split(b"\r\n\r\n", 1)[1] == b"OK", response
                total = time.perf_counter() - total_start
                log.flush()
                log.seek(0)
                handshakes = log.read().count("caos-iroh: connected ")
                ordered = sorted(samples)
                print(json.dumps({"requests": len(samples), "p50_ms": ordered[99],
                                  "p99_ms": ordered[197], "total_seconds": total,
                                  "quic_handshakes": handshakes, "samples_ms": samples}))
            finally:
                for process in (pin, server):
                    if process is not None:
                        process.terminate()
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait()


if __name__ == "__main__":
    main()
