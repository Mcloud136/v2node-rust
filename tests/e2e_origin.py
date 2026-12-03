#!/usr/bin/env python3
"""TCP origin used by tests/e2e_resilience.sh.

Modes:
  echo         read payload, wait --delay seconds, echo it back.
  half-close   read the first payload chunk, send ORIGIN_DONE, half-close the
               write side (FIN), then keep reading the client tail for up to
               --tail-wait seconds and record it hex-encoded to --record.
"""
import argparse
import socket
import socketserver
import threading
import time


class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(10)
        if self.server.mode == "echo":
            data = b""
            # Read until the relay pauses (payload fully forwarded), then echo.
            self.request.settimeout(0.15)
            while True:
                try:
                    chunk = self.request.recv(65536)
                except (TimeoutError, socket.timeout):
                    break
                if not chunk:
                    return
                data += chunk
            time.sleep(self.server.delay)
            self.request.sendall(data)
            return
        # half-close
        first = self.request.recv(65536)
        time.sleep(self.server.delay)
        self.request.sendall(b"ORIGIN_DONE")
        try:
            self.request.shutdown(socket.SHUT_WR)
        except OSError:
            pass
        received = bytearray()
        deadline = time.monotonic() + self.server.tail_wait
        while time.monotonic() < deadline:
            try:
                self.request.settimeout(max(0.05, deadline - time.monotonic()))
                chunk = self.request.recv(65536)
            except (TimeoutError, socket.timeout):
                break
            if not chunk:
                break
            received.extend(chunk)
        with open(self.server.record, "a", encoding="utf-8") as handle:
            handle.write(received.hex() + "\n")


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode", choices=["echo", "half-close"], default="echo")
    parser.add_argument(
        "--host",
        default="127.0.0.1",
        help="bind address; the DNS-race check binds the lo alias instead",
    )
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--port-file", required=True)
    parser.add_argument("--delay", type=float, default=0.0)
    parser.add_argument("--tail-wait", type=float, default=3.0)
    parser.add_argument("--record", default="")
    args = parser.parse_args()

    server = Server((args.host, args.port), Handler)
    server.mode = args.mode
    server.delay = args.delay
    server.tail_wait = args.tail_wait
    server.record = args.record
    with open(args.port_file, "w", encoding="utf-8") as handle:
        handle.write(str(server.server_address[1]))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    print(f"ORIGIN_READY mode={args.mode}", flush=True)
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
