"""客户端单元测试：用本地假 HTTP 服务验证请求格式与错误映射，不依赖 hippo-server。

错了的后果：请求头 / 路径 / 参数拼错会让所有调用在真实服务上失败；错误没转成 HippoError
会让调用方拿到 None 或裸 urllib 异常。
"""

import json
import os
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

from hippo_sdk import HippoClient, HippoError  # noqa: E402


class _Handler(BaseHTTPRequestHandler):
    last = {}  # type: dict

    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(n)
        _Handler.last = {"path": self.path, "headers": dict(self.headers), "body": json.loads(body or b"{}")}
        if self.path.endswith("/boom"):
            self._send(404, {"status": "error", "error": {"code": "NOT_FOUND", "message": "不存在"}})
        elif self.path.endswith("/garbage"):
            self._send(200, None, raw=b"<html>not json</html>")
        else:
            self._send(200, {"status": "ok", "result": {"echo": _Handler.last["body"]}})

    def _send(self, status, obj, raw=None):
        data = raw if raw is not None else json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


class ClientUnitTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.httpd = HTTPServer(("127.0.0.1", 0), _Handler)
        cls.url = "http://127.0.0.1:{}".format(cls.httpd.server_address[1])
        threading.Thread(target=cls.httpd.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        cls.httpd.shutdown()
        cls.httpd.server_close()

    def test_headers_and_path(self):
        c = HippoClient(self.url + "/", api_key="k", account="a", user="u", agent="g")
        r = c.call("fs.ls", {"uri": "hippo://resources"})
        self.assertEqual(r["echo"], {"uri": "hippo://resources"})
        self.assertEqual(_Handler.last["path"], "/api/v1/fs.ls")
        h = {k.lower(): v for k, v in _Handler.last["headers"].items()}
        self.assertEqual(h["x-api-key"], "k")
        self.assertEqual(h["x-hippo-account"], "a")
        self.assertEqual(h["x-hippo-user"], "u")
        self.assertEqual(h["x-hippo-agent"], "g")

    def test_none_params_dropped(self):
        HippoClient(self.url).ls(uri=None, recursive=True)
        self.assertEqual(_Handler.last["body"], {"recursive": True})

    def test_method_op_names(self):
        c = HippoClient(self.url)
        cases = [
            (lambda: c.status(), "system.status"),
            (lambda: c.read("hippo://x"), "content.read"),
            (lambda: c.find("q"), "search.find"),
            (lambda: c.session_add_message("s", "user", "hi"), "sessions.add_message"),
            (lambda: c.task_get("t"), "tasks.get"),
            (lambda: c.compile("hippo://x"), "compile"),
            (lambda: c.bot_chat("hi"), "bot.chat"),
        ]
        for fn, op in cases:
            fn()
            self.assertEqual(_Handler.last["path"], "/api/v1/" + op)

    def test_shell_method_params(self):
        c = HippoClient(self.url)
        c.compile("hippo://resources/a", wait=False)
        self.assertEqual(_Handler.last["body"], {"uri": "hippo://resources/a", "wait": False})
        c.compile()
        self.assertEqual(_Handler.last["body"], {})
        c.bot_chat("你好", session_id="s1", max_steps=2)
        self.assertEqual(_Handler.last["body"], {"message": "你好", "session_id": "s1", "max_steps": 2})
        c.bot_chat("你好")
        self.assertEqual(_Handler.last["body"], {"message": "你好"})

    def test_server_error(self):
        with self.assertRaises(HippoError) as cm:
            HippoClient(self.url).call("boom")
        self.assertEqual(cm.exception.code, "NOT_FOUND")
        self.assertEqual(cm.exception.message, "不存在")
        self.assertEqual(cm.exception.http_status, 404)

    def test_bad_response(self):
        with self.assertRaises(HippoError) as cm:
            HippoClient(self.url).call("garbage")
        self.assertEqual(cm.exception.code, "BAD_RESPONSE")

    def test_connection_error(self):
        with self.assertRaises(HippoError) as cm:
            HippoClient("http://127.0.0.1:1", timeout=2).status()
        self.assertEqual(cm.exception.code, "CONNECTION_ERROR")


if __name__ == "__main__":
    unittest.main()
