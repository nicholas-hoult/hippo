"""联调测试用：起一个临时 hippo-server（hash embedding、随机端口、临时 HIPPO_HOME）。

二进制路径取环境变量 HIPPO_SERVER_BIN，默认仓库内 dist/bin/hippo-server。
"""

import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request
from typing import Optional

API_KEY = "test-root-key"


def server_bin() -> str:
    default = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "dist", "bin", "hippo-server")
    return os.environ.get("HIPPO_SERVER_BIN") or os.path.normpath(default)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class TempServer:
    def __init__(self, with_bot: bool = False) -> None:
        self.with_bot = with_bot
        self.home = tempfile.mkdtemp(prefix="hippo-sdk-test-")
        self.port = free_port()
        self.url = "http://127.0.0.1:{}".format(self.port)
        self.proc: Optional[subprocess.Popen] = None

    def start(self) -> None:
        conf = {"embedding": {"provider": "hash", "dimension": 512}, "server": {"root_api_key": API_KEY}}
        with open(os.path.join(self.home, "hippo.conf"), "w") as f:
            json.dump(conf, f)
        env = dict(os.environ, HIPPO_HOME=self.home)
        cmd = [server_bin(), "--port", str(self.port)]
        if self.with_bot:
            cmd.append("--with-bot")
        self.proc = subprocess.Popen(
            cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        deadline = time.time() + 20
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("hippo-server 提前退出")
            try:
                urllib.request.urlopen(self.url + "/health", timeout=1).read()
                return
            except OSError:
                time.sleep(0.1)
        self.stop()
        raise RuntimeError("hippo-server 启动超时")

    def stop(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        shutil.rmtree(self.home, ignore_errors=True)
