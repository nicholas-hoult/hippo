"""Hippo HTTP API 的薄封装：仅用标准库（urllib）。

协议（以 crates/cli/src/bin/server.rs 为准）：
  POST {base_url}/api/v1/<op>，请求体为 JSON 参数
  请求头 X-API-Key、X-Hippo-Account / X-Hippo-User / X-Hippo-Agent
  成功：{"status": "ok", "result": ...}
  失败：{"status": "error", "error": {"code": ..., "message": ...}}
"""

import json
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Sequence, Union

__all__ = ["HippoClient", "HippoError"]

JSON = Any


class HippoError(Exception):
    """服务端返回的错误，或网络 / 协议层错误。

    code: 服务端错误码（如 NOT_FOUND、INVALID_ARGUMENT）；本地错误为
          CONNECTION_ERROR / BAD_RESPONSE。
    message: 错误描述。
    http_status: HTTP 状态码，没有响应时为 None。
    """

    def __init__(self, code: str, message: str, http_status: Optional[int] = None) -> None:
        super().__init__("[{}] {}".format(code, message))
        self.code = code
        self.message = message
        self.http_status = http_status


def _clean(params: Dict[str, Any]) -> Dict[str, Any]:
    """去掉值为 None 的参数，让服务端使用默认值。"""
    return {k: v for k, v in params.items() if v is not None}


class HippoClient:
    """hippo-server 客户端。

    >>> c = HippoClient("http://127.0.0.1:1933", api_key="...")
    >>> c.add_resource("hello", name="hello.md")
    >>> c.find("hello")
    """

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:1933",
        api_key: Optional[str] = None,
        account: Optional[str] = None,
        user: Optional[str] = None,
        agent: Optional[str] = None,
        timeout: float = 60.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        headers = {"Content-Type": "application/json", "Accept": "application/json"}
        if api_key:
            headers["X-API-Key"] = api_key
        if account:
            headers["X-Hippo-Account"] = account
        if user:
            headers["X-Hippo-User"] = user
        if agent:
            headers["X-Hippo-Agent"] = agent
        self._headers = headers

    # ── 通用入口 ──

    def call(self, op: str, params: Optional[Dict[str, Any]] = None) -> JSON:
        """调用任意 op（如 "fs.ls"），返回 result 字段；出错抛 HippoError。"""
        url = "{}/api/v1/{}".format(self.base_url, op.strip("/"))
        body = json.dumps(_clean(params or {}), ensure_ascii=False).encode("utf-8")
        req = urllib.request.Request(url, data=body, headers=self._headers, method="POST")
        status: Optional[int] = None
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                status = resp.status
                raw = resp.read()
        except urllib.error.HTTPError as e:
            status = e.code
            raw = e.read()
        except (urllib.error.URLError, OSError) as e:
            raise HippoError("CONNECTION_ERROR", "无法连接 {}: {}".format(self.base_url, e)) from e
        try:
            data = json.loads(raw.decode("utf-8"))
        except ValueError as e:
            raise HippoError("BAD_RESPONSE", "响应不是合法 JSON（HTTP {}）".format(status), status) from e
        if not isinstance(data, dict):
            raise HippoError("BAD_RESPONSE", "响应格式异常（HTTP {}）".format(status), status)
        if data.get("status") == "ok":
            return data.get("result")
        err = data.get("error") or {}
        raise HippoError(str(err.get("code", "UNKNOWN")), str(err.get("message", "")), status)

    # ── 系统 / 任务 ──

    def health(self) -> JSON:
        return self.call("system.health")

    def status(self) -> JSON:
        return self.call("system.status")

    def task_get(self, task_id: str) -> JSON:
        return self.call("tasks.get", {"task_id": task_id})

    def task_list(self) -> JSON:
        return self.call("tasks.list")

    def wait(self, timeout: Optional[int] = None) -> JSON:
        """等待后台任务跑完（system.wait），返回 {"idle": bool}。timeout 单位秒。"""
        return self.call("system.wait", {"timeout": timeout})

    # ── 文件系统 ──

    def ls(
        self,
        uri: Optional[str] = None,
        recursive: Optional[bool] = None,
        simple: Optional[bool] = None,
        node_limit: Optional[int] = None,
    ) -> JSON:
        return self.call("fs.ls", {"uri": uri, "recursive": recursive, "simple": simple, "node_limit": node_limit})

    def tree(self, uri: Optional[str] = None, level_limit: Optional[int] = None, node_limit: Optional[int] = None) -> JSON:
        return self.call("fs.tree", {"uri": uri, "level_limit": level_limit, "node_limit": node_limit})

    def stat(self, uri: str) -> JSON:
        return self.call("fs.stat", {"uri": uri})

    def mkdir(self, uri: str) -> JSON:
        return self.call("fs.mkdir", {"uri": uri})

    def rm(self, uri: str, recursive: Optional[bool] = None) -> JSON:
        return self.call("fs.rm", {"uri": uri, "recursive": recursive})

    def mv(self, from_uri: str, to_uri: str) -> JSON:
        return self.call("fs.mv", {"from_uri": from_uri, "to_uri": to_uri})

    # ── 内容 ──

    def read(self, uri: str, offset: Optional[int] = None, limit: Optional[int] = None) -> str:
        return self.call("content.read", {"uri": uri, "offset": offset, "limit": limit})

    def abstract(self, uri: str) -> str:
        return self.call("content.abstract", {"uri": uri})

    def overview(self, uri: str) -> str:
        return self.call("content.overview", {"uri": uri})

    def write(self, uri: str, content: str, mode: Optional[str] = None) -> JSON:
        """写入文件；mode="append" 为追加，默认覆盖。"""
        return self.call("content.write", {"uri": uri, "content": content, "mode": mode})

    # ── 资源 / 技能 ──

    def add_resource(
        self,
        text: Optional[str] = None,
        name: Optional[str] = None,
        parent: Optional[str] = None,
        to: Optional[str] = None,
        reason: Optional[str] = None,
        files: Optional[Sequence[Dict[str, str]]] = None,
        wait: Optional[bool] = None,
    ) -> JSON:
        """添加文本资源。files 为 [{"rel": 相对路径, "content": 文本}, ...] 时按多文件目录导入。
        wait=False 时返回 {"status": "accepted", "task_id": ...}，用 task_get / wait 查询。"""
        return self.call(
            "resources.add",
            {"text": text, "name": name, "parent": parent, "to": to, "reason": reason, "files": files, "wait": wait},
        )

    def add_skill(self, data: str) -> JSON:
        return self.call("skills.add", {"data": data})

    # ── 检索 ──

    def find(
        self,
        query: str,
        target_uri: Optional[str] = None,
        limit: Optional[int] = None,
        score_threshold: Optional[float] = None,
        context_type: Optional[str] = None,
        include_dirs: Optional[bool] = None,
    ) -> JSON:
        return self.call(
            "search.find",
            {
                "query": query,
                "target_uri": target_uri,
                "limit": limit,
                "score_threshold": score_threshold,
                "context_type": context_type,
                "include_dirs": include_dirs,
            },
        )

    def search(
        self,
        query: str,
        session_id: Optional[str] = None,
        target_uri: Optional[str] = None,
        limit: Optional[int] = None,
        score_threshold: Optional[float] = None,
        context_type: Optional[str] = None,
        include_dirs: Optional[bool] = None,
    ) -> JSON:
        """带会话上下文的检索；不传 session_id 时与 find 等价。"""
        return self.call(
            "search.search",
            {
                "query": query,
                "session_id": session_id,
                "target_uri": target_uri,
                "limit": limit,
                "score_threshold": score_threshold,
                "context_type": context_type,
                "include_dirs": include_dirs,
            },
        )

    def grep(
        self,
        pattern: str,
        uri: Optional[str] = None,
        case_insensitive: Optional[bool] = None,
        node_limit: Optional[int] = None,
    ) -> JSON:
        return self.call(
            "search.grep",
            {"pattern": pattern, "uri": uri, "case_insensitive": case_insensitive, "node_limit": node_limit},
        )

    def glob(self, pattern: str, uri: Optional[str] = None, node_limit: Optional[int] = None) -> JSON:
        return self.call("search.glob", {"pattern": pattern, "uri": uri, "node_limit": node_limit})

    # ── 关联 ──

    def link(self, from_uri: str, to_uris: Union[str, Sequence[str]], reason: Optional[str] = None) -> JSON:
        return self.call("relations.link", {"from_uri": from_uri, "to_uris": to_uris, "reason": reason})

    def unlink(self, from_uri: str, to_uri: str) -> JSON:
        return self.call("relations.unlink", {"from_uri": from_uri, "to_uri": to_uri})

    def relations(self, uri: str) -> JSON:
        return self.call("relations.list", {"uri": uri})

    # ── 会话 ──

    def session_create(self, session_id: Optional[str] = None) -> JSON:
        return self.call("sessions.create", {"session_id": session_id})

    def session_list(self) -> JSON:
        return self.call("sessions.list")

    def session_get(self, session_id: str) -> JSON:
        return self.call("sessions.get", {"session_id": session_id})

    def session_delete(self, session_id: str) -> JSON:
        return self.call("sessions.delete", {"session_id": session_id})

    def session_add_message(
        self,
        session_id: str,
        role: str,
        content: Optional[str] = None,
        parts: Optional[List[Dict[str, Any]]] = None,
    ) -> JSON:
        """追加消息：content 为纯文本，或用 parts 传完整的 part 列表（二选一）。"""
        return self.call("sessions.add_message", {"session_id": session_id, "role": role, "content": content, "parts": parts})

    def session_used(self, session_id: str, contexts: Optional[Sequence[str]] = None, skill: Optional[str] = None) -> JSON:
        return self.call("sessions.used", {"session_id": session_id, "contexts": contexts, "skill": skill})

    def session_commit(self, session_id: str, wait: Optional[bool] = None) -> JSON:
        """提交会话（归档 + 提取记忆）。wait=True 同步等待提取完成，默认异步返回 task_id。"""
        return self.call("sessions.commit", {"session_id": session_id, "wait": wait})

    # ── 对话 ──

    def chat_ask(self, query: str, session_id: Optional[str] = None, limit: Optional[int] = None) -> JSON:
        return self.call("chat.ask", {"query": query, "session_id": session_id, "limit": limit})

    # ── 编译 / 内置 Bot ──

    def compile(self, uri: Optional[str] = None, wait: Optional[bool] = None) -> JSON:
        """编译目录（默认 hippo://resources），需要 admin / root。
        同步返回 {"files", "dirs", "failed"}；wait=False 时返回 {"status": "accepted", "task_id"}。"""
        return self.call("compile", {"uri": uri, "wait": wait})

    def bot_chat(self, message: str, session_id: Optional[str] = None, max_steps: Optional[int] = None) -> JSON:
        """与内置 Bot 对话，返回 {"session_id", "answer", "steps", "sources"}。
        不传 session_id 则新建会话；max_steps 取值 1~8，默认 4。
        服务端必须以 --with-bot 启动，否则抛 HippoError(code="NOT_FOUND", http_status=404)。
        没配 VLM 时 answer 为 None，sources 仍有检索到的 URI。"""
        return self.call("bot.chat", {"message": message, "session_id": session_id, "max_steps": max_steps})
