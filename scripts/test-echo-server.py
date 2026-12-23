#!/usr/bin/env python3
"""隔离测试用本机回显服务（Python 标准库，ThreadingHTTPServer）。

只监听 127.0.0.1；记录每次调用的原始请求行、请求头、正文与调用次数。
所有响应带 Connection: close，慢响应在线程里等待，客户端提前断开不会影响后续请求。
仅供接口调试工作区验收，不访问外部网络。
"""
import argparse
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

STATE = {"total": 0, "notifications": 0, "calls": []}
LOCK = threading.Lock()
LOG_FILE = None


def persist():
    if not LOG_FILE:
        return
    try:
        with LOCK:
            payload = json.dumps(STATE, ensure_ascii=False, indent=2)
        with open(LOG_FILE, "w", encoding="utf-8") as handle:
            handle.write(payload)
    except Exception:
        pass


class EchoHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        return

    def _json(self, status, payload):
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("X-Echo-Service", "jitter-test")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(body)
        except Exception:
            pass
        self.close_connection = True

    def _snapshot(self):
        with LOCK:
            return {
                "total": STATE["total"],
                "notifications": STATE["notifications"],
                "calls": list(STATE["calls"]),
            }

    def _handle(self):
        parsed = urlsplit(self.path)
        path = parsed.path
        raw_query = parsed.query
        if path == "/counters":
            self._json(200, self._snapshot())
            return
        if path == "/reset":
            with LOCK:
                STATE["total"] = 0
                STATE["notifications"] = 0
                STATE["calls"] = []
            persist()
            self._json(200, {"ok": True})
            return

        length = int(self.headers.get("Content-Length") or 0)
        raw_body = self.rfile.read(length) if length > 0 else b""
        body_text = raw_body.decode("utf-8", errors="replace")
        is_notify = path.startswith("/notify")
        headers = {}
        for name, value in self.headers.items():
            headers[name.lower()] = value
        call = {
            "method": self.command,
            "rawUrl": self.path,
            "path": path,
            "rawQuery": raw_query,
            "headers": headers,
            "body": body_text,
            "at": int(time.time() * 1000),
        }
        with LOCK:
            STATE["total"] += 1
            if is_notify:
                STATE["notifications"] += 1
            call["index"] = STATE["total"]
            STATE["calls"].append(call)
            if len(STATE["calls"]) > 500:
                del STATE["calls"][: len(STATE["calls"]) - 500]
        persist()

        query = parse_qs(raw_query, keep_blank_values=True)
        delay_raw = (query.get("_delay") or query.get("ms") or [None])[0]
        try:
            delay = float(delay_raw) if delay_raw is not None else 0
        except ValueError:
            delay = 0
        if delay > 0:
            time.sleep(min(delay, 30.0))

        if path == "/large":
            try:
                bytes_count = max(0, int((query.get("bytes") or ["200000"])[0]))
            except ValueError:
                bytes_count = 200000
            data = b"A" * bytes_count
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                self.wfile.write(data)
            except Exception:
                pass
            self.close_connection = True
            return
        if path == "/html":
            data = (
                '<!doctype html><html><body><h1>Hostile</h1>'
                '<script>window.__jitterPwned = true; document.body.dataset.pwned = "1"</script>'
                '<img src=x onerror="window.__jitterPwned=true"></body></html>'
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                self.wfile.write(data)
            except Exception:
                pass
            self.close_connection = True
            return
        if path.startswith("/status/"):
            try:
                code = int(path[len("/status/") :])
            except ValueError:
                code = 500
            if code < 100 or code > 599:
                code = 500
            self._json(code, {"ok": False, "requestedStatus": code})
            return
        if path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "/echo?from=redirect")
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            return
        snapshot = self._snapshot()
        self._json(
            200,
            {
                "ok": True,
                "service": "jitter-test-echo",
                "method": call["method"],
                "rawUrl": call["rawUrl"],
                "path": call["path"],
                "rawQuery": call["rawQuery"],
                "headers": call["headers"],
                "body": call["body"],
                "notifications": snapshot["notifications"],
                "total": snapshot["total"],
            },
        )

    do_GET = _handle
    do_POST = _handle
    do_PUT = _handle
    do_PATCH = _handle
    do_DELETE = _handle
    do_HEAD = _handle
    do_OPTIONS = _handle


class ReusableThreadingHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


def main():
    global LOG_FILE
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=18081)
    parser.add_argument("--log", default=None)
    args = parser.parse_args()
    LOG_FILE = args.log
    server = ReusableThreadingHTTPServer(("127.0.0.1", args.port), EchoHandler)
    print(f"[echo] listening on http://127.0.0.1:{args.port} log={LOG_FILE}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
