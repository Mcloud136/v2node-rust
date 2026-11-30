#!/usr/bin/env python3
"""Reference implementation for the wxmuma capability token v1 fixed vector."""

import base64
import hashlib
import hmac
import struct

DOMAIN = b"wxmuma-capability/v1\0"


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def encode_payload(fields: dict) -> bytes:
    kid = fields["kid"].encode("utf-8")
    method = fields["method"].encode("ascii")
    scheme = fields["scheme"].encode("ascii")
    host = fields["normalized_host"].encode("ascii")
    target = fields["raw_request_target"].encode("utf-8")
    key = base64.b64decode(fields["sec_websocket_key_base64"], validate=True)
    nonce = bytes.fromhex(fields["nonce_hex"])
    return b"".join(
        [
            bytes([1, len(kid)]),
            kid,
            struct.pack(">I", fields["node_id"]),
            bytes([len(method)]),
            method,
            bytes([len(scheme)]),
            scheme,
            struct.pack(">H", len(host)),
            host,
            struct.pack(">H", len(target)),
            target,
            bytes([len(key)]),
            key,
            struct.pack(">q", fields["iat"]),
            struct.pack(">q", fields["exp"]),
            bytes([len(nonce)]),
            nonce,
        ]
    )


def make_token(secret: bytes, fields: dict) -> str:
    payload = encode_payload(fields)
    payload_b64 = b64url(payload)
    mac = hmac.new(secret, DOMAIN + f"v1.{payload_b64}".encode("ascii"), hashlib.sha256).digest()
    return f"v1.{payload_b64}.{b64url(mac)}"


def main() -> None:
    secret = bytes(range(32))
    fields = {
        "kid": "k2026-01",
        "node_id": 10,
        "method": "GET",
        "scheme": "wss",
        "normalized_host": "hk2.example.com",
        "raw_request_target": "/cdn-api?x=1",
        "sec_websocket_key_base64": "AAECAwQFBgcICQoLDA0ODw==",
        "iat": 1796000000,
        "exp": 1796000300,
        "nonce_hex": "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
    }
    expected = (
        "v1.AQhrMjAyNi0wMQAAAAoDR0VUA3dzcwAPaGsyLmV4YW1wbGUuY29tAAwvY2RuLWFwaT94PTEQ"
        "AAECAwQFBgcICQoLDA0ODwAAAABrDMkAAAAAAGsMyiwQ8PHy8_T19vf4-fr7_P3-_w."
        "W0UBcECv5kBsONuFMxaNjBGcensSx1ydRsFUCrba578"
    )
    actual = make_token(secret, fields)
    if actual != expected:
        raise SystemExit(f"vector mismatch: {actual}")
    print("CAPABILITY_VECTOR_OK")


if __name__ == "__main__":
    main()
