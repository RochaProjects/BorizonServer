#!/usr/bin/env python3
"""Smoke: pede STATUS (server list ping) e confirma versão 26.3.

Uso: smoke_status.py [host] [porta]
"""
import json
import socket
import sys

HOST = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1"
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 25565
PROTOCOL = 777


def varint(n):
    out = bytearray()
    n &= 0xFFFFFFFF
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def packet(pid, payload=b""):
    body = varint(pid) + payload
    return varint(len(body)) + body


def read_varint(sock, buf):
    result = shift = 0
    while True:
        while not buf:
            chunk = sock.recv(4096)
            if not chunk:
                raise ConnectionError("servidor fechou a conexão")
            buf += chunk
        b = buf.pop(0)
        result |= (b & 0x7F) << shift
        if not b & 0x80:
            return result
        shift += 7


with socket.create_connection((HOST, PORT), timeout=30) as sock:
    host = HOST.encode()
    handshake = varint(PROTOCOL) + varint(len(host)) + host + PORT.to_bytes(2, "big") + varint(1)
    sock.sendall(packet(0, handshake))
    sock.sendall(packet(0))  # status request
    buf = bytearray()
    length = read_varint(sock, buf)
    while len(buf) < length:
        buf += sock.recv(65536)
    body = bytes(buf[:length])
    # pula packet id (varint) e lê a string JSON
    i = 0
    while body[i] & 0x80:
        i += 1
    i += 1
    str_len = shift = 0
    while True:
        b = body[i]
        i += 1
        str_len |= (b & 0x7F) << shift
        if not b & 0x80:
            break
        shift += 7
    status = json.loads(body[i:i + str_len].decode())
    version = status.get("version", {})
    print("STATUS:", version)
    assert version.get("name") == "26.3", f"versão inesperada: {version}"
    print("smoke ok: servidor respondeu STATUS 26.3")
