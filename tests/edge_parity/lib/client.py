"""Checks curl cannot make on its own, standard library only (run with `python3 -I`).

  client.py cert      <host> <port> <cafile>             -> prints "serial=<hex> notAfter=<...> san=<...>"
  client.py websocket <host> <port> <cafile>             -> 3 text messages and 1 binary echoed over wss
  client.py sse       <host> <port> <cafile> <path>      -> first event must arrive before the stream ends
  client.py load      <host> <port> <cafile> <seconds>   -> 16 clients send all the time; no request may fail

Every check connects to 127.0.0.1:<port> with SNI and Host set to <host>, verifying the
certificate against <cafile> (the Pebble root, or the bench's self-signed one). Exit 0 = pass.
"""

import base64
import hashlib
import http.client
import os
import socket
import ssl
import sys
import threading
import time

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def tls_connect(host, port, cafile, alpn):
    ctx = ssl.create_default_context(cafile=cafile)
    ctx.set_alpn_protocols(alpn)
    raw = socket.create_connection(("127.0.0.1", int(port)), timeout=10)
    return ctx.wrap_socket(raw, server_hostname=host)


def cmd_cert(host, port, cafile):
    sock = tls_connect(host, port, cafile, ["http/1.1"])
    cert = sock.getpeercert()
    sock.close()
    san = ",".join(v for k, v in cert.get("subjectAltName", ()) if k == "DNS")
    print(f"serial={cert['serialNumber']} notAfter={cert['notAfter']!r} san={san}")
    return 0 if host in san.split(",") else 1


def read_http_head(sock):
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            raise RuntimeError("connection closed before the response head")
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    return head.decode("latin-1"), rest


def ws_frame(opcode, payload):
    mask = os.urandom(4)
    n = len(payload)
    if n < 126:
        header = bytes([0x80 | opcode, 0x80 | n])
    elif n < 65536:
        header = bytes([0x80 | opcode, 0x80 | 126]) + n.to_bytes(2, "big")
    else:
        header = bytes([0x80 | opcode, 0x80 | 127]) + n.to_bytes(8, "big")
    return header + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload))


class Reader:
    def __init__(self, sock, initial):
        self.sock, self.buf = sock, initial

    def take(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("connection closed mid-frame")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def frame(self):
        h = self.take(2)
        op, n = h[0] & 0x0F, h[1] & 0x7F
        if n == 126:
            n = int.from_bytes(self.take(2), "big")
        elif n == 127:
            n = int.from_bytes(self.take(8), "big")
        if h[1] & 0x80:
            mask = self.take(4)
            return op, bytes(b ^ mask[i % 4] for i, b in enumerate(self.take(n)))
        return op, self.take(n)


def cmd_websocket(host, port, cafile):
    sock = tls_connect(host, port, cafile, ["http/1.1"])
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall(
        (
            f"GET /socket HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode()
    )
    head, rest = read_http_head(sock)
    status = head.split("\r\n", 1)[0]
    if " 101 " not in status + " ":
        print(f"no upgrade: {status}")
        return 1
    want = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
    if want not in head:
        print("bad Sec-WebSocket-Accept")
        return 1
    reader = Reader(sock, rest)
    messages = [(0x1, b"hello"), (0x1, "olá edge ✓".encode()), (0x2, os.urandom(300)), (0x1, b"x" * 70000)]
    for op, payload in messages:
        sock.sendall(ws_frame(op, payload))
        got_op, got = reader.frame()
        if (got_op, got) != (op, payload):
            print(f"echo mismatch: sent op={op} len={len(payload)}, got op={got_op} len={len(got)}")
            return 1
    sock.sendall(ws_frame(0x8, b"\x03\xe8"))
    got_op, _ = reader.frame()
    sock.close()
    if got_op != 0x8:
        print(f"expected close frame, got op={got_op}")
        return 1
    print(f"echoed {len(messages)} frames (text, utf-8, binary, 70 KB) and closed")
    return 0


def cmd_sse(host, port, cafile, path):
    sock = tls_connect(host, port, cafile, ["http/1.1"])
    start = time.monotonic()
    sock.sendall(
        f"GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept: text/event-stream\r\n"
        f"Accept-Encoding: gzip, br\r\nConnection: close\r\n\r\n".encode()
    )
    head, rest = read_http_head(sock)
    if " 200 " not in head.split("\r\n", 1)[0] + " ":
        print(f"status: {head.splitlines()[0]}")
        return 1
    if "content-encoding:" in head.lower():
        print("SSE response was compressed: a stream must pass through as is")
        return 1
    data, first_at = rest, None
    while True:
        if first_at is None and b"data:" in data:
            first_at = time.monotonic() - start
        chunk = sock.recv(65536)
        if not chunk:
            break
        data += chunk
    end_at = time.monotonic() - start
    if first_at is None and b"data:" in data:
        first_at = end_at
    sock.close()
    events = data.count(b"event: tick")
    print(f"events={events} first_event={first_at:.2f}s stream_end={end_at:.2f}s")
    # The upstream sends 3 events 1.5 s apart: unbuffered, the first one lands ~3 s before the end.
    if events != 3 or first_at is None or first_at > 1.0 or end_at - first_at < 2.0:
        print("stream was buffered or cut short")
        return 1
    return 0


class Pinned(http.client.HTTPSConnection):
    """HTTPS to 127.0.0.1 for whatever host is asked."""

    def __init__(self, host, port, cafile):
        super().__init__(host, int(port), timeout=10)
        self.cafile = cafile

    def connect(self):
        self.sock = tls_connect(self.host, self.port, self.cafile, ["http/1.1"])


def cmd_load(host, port, cafile, seconds):
    until = time.monotonic() + float(seconds)
    counts, failures, lock = {"sent": 0, "connections": 0}, [], threading.Lock()

    def client(keep_alive):
        conn, sent, opened = None, 0, 0
        while time.monotonic() < until:
            try:
                if conn is None:
                    conn, opened = Pinned(host, port, cafile), opened + 1
                conn.request("GET", "/hello")
                response = conn.getresponse()
                body = response.read()
                if response.status != 200 or not body:
                    raise RuntimeError(f"status {response.status}")
                sent += 1
                # A draining edge says `Connection: close`; the next request opens a new one.
                if response.will_close or not keep_alive:
                    conn.close()
                    conn = None
            except Exception as exc:  # noqa: BLE001 - every error is a request a user lost
                with lock:
                    failures.append(f"{type(exc).__name__}: {exc}")
                conn = None
        with lock:
            counts["sent"] += sent
            counts["connections"] += opened

    # Half keep their connection, half open one per request.
    clients = [threading.Thread(target=client, args=(i % 2 == 0,)) for i in range(16)]
    for thread in clients:
        thread.start()
    for thread in clients:
        thread.join()
    failed = f", first: {failures[0]}" if failures else ""
    print(f"{counts['sent']} requests on {counts['connections']} connections, {len(failures)} failed{failed}")
    return 0 if counts["sent"] and not failures else 1


def main(argv):
    cmd, args = argv[1], argv[2:]
    try:
        return {"cert": cmd_cert, "websocket": cmd_websocket, "sse": cmd_sse, "load": cmd_load}[cmd](*args)
    except Exception as exc:  # noqa: BLE001 - every failure is a failed check with its reason
        print(f"{type(exc).__name__}: {exc}")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
