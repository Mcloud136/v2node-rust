#!/usr/bin/env python3
"""Minimal VLESS-over-WebSocket probe used by tests/e2e_resilience.sh.

Implements just enough of RFC 6455 (client masking, binary/close/ping frames)
plus the fixed VLESS header to exercise the node's WS path without external
clients. TEST-ONLY: the script never prints the UUID or payload bytes.
"""
import argparse
import base64
import os
import socket
import struct
import sys
import time
import uuid

OP_BIN = 0x2
OP_CLOSE = 0x8
OP_PING = 0x9
OP_PONG = 0xA


def recv_exact(sock, size, timeout):
    sock.settimeout(timeout)
    data = b""
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        if not chunk:
            raise EOFError("socket closed")
        data += chunk
    return data


def send_frame(sock, opcode, payload):
    header = bytearray([0x80 | opcode])
    mask = os.urandom(4)
    length = len(payload)
    if length < 126:
        header.append(0x80 | length)
    elif length < 65536:
        header.append(0x80 | 126)
        header += struct.pack("!H", length)
    else:
        header.append(0x80 | 127)
        header += struct.pack("!Q", length)
    header += mask
    masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    sock.sendall(bytes(header) + masked)


def recv_frame(sock, timeout):
    header = recv_exact(sock, 2, timeout)
    opcode = header[0] & 0x0F
    masked = (header[1] & 0x80) != 0
    length = header[1] & 0x7F
    if length == 126:
        length = struct.unpack("!H", recv_exact(sock, 2, timeout))[0]
    elif length == 127:
        length = struct.unpack("!Q", recv_exact(sock, 8, timeout))[0]
    mask = recv_exact(sock, 4, timeout) if masked else None
    payload = recv_exact(sock, length, timeout) if length else b""
    if mask:
        payload = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    return opcode, payload


def ws_connect(host, port, path, host_header, timeout):
    sock = socket.create_connection((host, port), timeout=timeout)
    key = base64.b64encode(os.urandom(16)).decode()
    request = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host_header}\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        "Sec-WebSocket-Version: 13\r\n\r\n"
    )
    sock.sendall(request.encode())
    response = b""
    while b"\r\n\r\n" not in response:
        chunk = sock.recv(4096)
        if not chunk:
            raise RuntimeError("websocket handshake closed")
        response += chunk
    status = response.split(b"\r\n", 1)[0]
    if b" 101 " not in status:
        raise RuntimeError(f"websocket handshake failed: {status!r}")
    return sock


def vless_header(uuid_value, command, target_host, target_port):
    header = bytearray([0])
    header += uuid.UUID(uuid_value).bytes
    header += bytes([0, command])
    header += struct.pack("!H", target_port)
    try:
        header += bytes([1]) + socket.inet_aton(target_host)
    except OSError:
        name = target_host.encode()
        if len(name) > 255:
            raise SystemExit("target host too long")
        header += bytes([2, len(name)]) + name
    return bytes(header)


def read_until(sock, buffer, wanted, deadline):
    """Read frames until `wanted` bytes are appended (responds to pings)."""
    while len(buffer) < wanted:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"timed out with {len(buffer)}/{wanted} bytes")
        opcode, payload = recv_frame(sock, remaining)
        if opcode == OP_BIN:
            buffer.extend(payload)
        elif opcode == OP_PING:
            send_frame(sock, OP_PONG, payload)
        elif opcode == OP_CLOSE:
            raise EOFError("server closed before the expected bytes")


def parse_url(url):
    if not url.startswith("ws://"):
        raise SystemExit("only ws:// urls are supported")
    rest = url[len("ws://"):]
    authority, _, path = rest.partition("/")
    host, _, port = authority.rpartition(":")
    return host, int(port), "/" + path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", required=True)
    parser.add_argument("--host", required=True)
    parser.add_argument("--uuid", required=True)
    parser.add_argument("--target", required=True, help="VLESS target host:port")
    parser.add_argument("--payload", default="hello")
    parser.add_argument("--payload-size", type=int, default=0)
    parser.add_argument("--mode", choices=["echo", "half-close"], default="echo")
    parser.add_argument("--tail", default="TAIL-1234TAIL-5678")
    parser.add_argument("--expect-prefix", default="ORIGIN_DONE")
    parser.add_argument("--timeout", type=float, default=10.0)
    args = parser.parse_args()

    target_host, _, target_port = args.target.rpartition(":")
    target_port = int(target_port)
    host, port, path = parse_url(args.url)
    payload = (
        b"x" * args.payload_size if args.payload_size > 0 else args.payload.encode()
    )
    started = time.monotonic()
    sock = ws_connect(host, port, path, args.host, args.timeout)
    try:
        send_frame(
            sock,
            OP_BIN,
            vless_header(args.uuid, 1, target_host, target_port) + payload,
        )
        deadline = time.monotonic() + args.timeout
        received = bytearray()
        if args.mode == "echo":
            read_until(sock, received, 2 + len(payload), deadline)
            if bytes(received[:2]) != b"\x00\x00":
                raise SystemExit("unexpected VLESS status")
            if bytes(received[2:]) != payload:
                raise SystemExit("echo payload mismatch")
        else:
            read_until(sock, received, 2 + len(args.expect_prefix), deadline)
            if bytes(received[:2]) != b"\x00\x00":
                raise SystemExit("unexpected VLESS status")
            if bytes(received[2:]) != args.expect_prefix.encode():
                raise SystemExit("unexpected origin prefix")
            # Origin already sent FIN. Upload the tail before processing the
            # server Close frame, as a real client would.
            time.sleep(0.2)
            send_frame(sock, OP_BIN, args.tail.encode())
            send_frame(sock, OP_BIN, b"-MORE")
        send_frame(sock, OP_CLOSE, b"\x03\xe8")
        # Drain until close/EOF (bounded); pings are answered.
        end = time.monotonic() + 2.0
        while time.monotonic() < end:
            try:
                opcode, data = recv_frame(sock, max(0.05, end - time.monotonic()))
            except (TimeoutError, EOFError, OSError):
                break
            if opcode == OP_CLOSE:
                break
            if opcode == OP_PING:
                send_frame(sock, OP_PONG, data)
    finally:
        sock.close()
    elapsed_ms = int((time.monotonic() - started) * 1000)
    print(f"WS_PROBE_OK mode={args.mode} bytes={len(payload)} elapsed_ms={elapsed_ms}")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:  # noqa: BLE001 - e2e helper prints a single line
        print(f"WS_PROBE_FAIL: {error}", file=sys.stderr)
        sys.exit(1)
