# hippo-sdk（Python）

Hippo HTTP API 的薄封装，仅用标准库，Python 3.8+。

## 安装

```bash
pip install ./sdk/python        # 或直接把 sdk/python 加进 PYTHONPATH
```

## 示例

```python
from hippo_sdk import HippoClient

c = HippoClient("http://127.0.0.1:PORT", api_key="<root_api_key>")
c.add_resource("hippo 是 Agent 上下文数据库", name="intro.md")
print(c.find("上下文数据库")["resources"][0]["uri"])
print(c.read("hippo://resources/intro.md"))
```

方法名与服务端 op 一一对应（`ls` → `fs.ls`、`find` → `search.find`、`session_commit` → `sessions.commit` ...）。
没有封装的 op 直接用 `c.call("op.name", {...})`。

构造参数：`api_key`、`account`、`user`、`agent`（对应请求头 `X-API-Key`、`X-Hippo-Account/User/Agent`）、`timeout`。

## compile 与内置 Bot

```python
c.compile("hippo://resources")                    # {"files": 2, "dirs": 1, "failed": []}，需要 admin / root
c.compile("hippo://resources", wait=False)        # {"status": "accepted", "task_id": ...}，之后用 c.wait() / c.task_get()

r = c.bot_chat("pineapple 是什么")                 # 不传 session_id 则新建会话
c.bot_chat("再说说", session_id=r["session_id"], max_steps=4)   # 续接会话，max_steps 取 1~8，默认 4
# 返回 {"session_id", "answer", "steps", "sources"}；服务端没配 VLM 时 answer 为 None，sources 是检索到的 URI
```

**`bot_chat` 需要服务端以 `hippo-server --with-bot` 启动**，否则抛 `HippoError`（`code == "NOT_FOUND"`、`http_status == 404`）。

## 错误处理

服务端错误、连接失败、响应不是合法 JSON 都抛 `HippoError`，带 `code`、`message`、`http_status`：

```python
from hippo_sdk import HippoError

try:
    c.read("hippo://resources/nope")
except HippoError as e:
    print(e.code, e.message, e.http_status)   # NOT_FOUND 不存在: ... 404
```

本地错误码：`CONNECTION_ERROR`、`BAD_RESPONSE`。

## 测试

```bash
cd sdk/python
python3 -m unittest discover -s tests -v
```

`test_client.py` 用本地假服务，不需要 hippo-server。`test_integration.py` 会启动
`dist/bin/hippo-server`（一份不带、一份带 `--with-bot`）（临时 `HIPPO_HOME`、随机端口、hash embedding），结束后自动关闭；
二进制在别处时设 `HIPPO_SERVER_BIN`，找不到则跳过。
