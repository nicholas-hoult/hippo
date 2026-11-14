// 客户端单元测试：用本地假 HTTP 服务验证请求格式与错误映射，不依赖 hippo-server。
// 错了的后果：请求头 / 路径 / 参数拼错会让所有调用在真实服务上失败；错误没转成 HippoError
// 会让调用方拿到 undefined 或裸 fetch 异常。
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { after, before, test } from "node:test";
import { HippoClient, HippoError } from "../dist/index.js";

let srv;
let url;
let last;

before(async () => {
  srv = createServer((req, res) => {
    let raw = "";
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      last = { method: req.method, path: req.url, headers: req.headers, body: JSON.parse(raw || "{}") };
      const send = (status, text) => {
        res.writeHead(status, { "Content-Type": "application/json" });
        res.end(text);
      };
      if (req.url.endsWith("/boom")) send(404, JSON.stringify({ status: "error", error: { code: "NOT_FOUND", message: "不存在" } }));
      else if (req.url.endsWith("/garbage")) send(200, "<html>not json</html>");
      else send(200, JSON.stringify({ status: "ok", result: { echo: last.body } }));
    });
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  url = `http://127.0.0.1:${srv.address().port}`;
});

after(() => srv.close());

test("请求头与路径", async () => {
  const c = new HippoClient({ baseUrl: url + "/", apiKey: "k", account: "a", user: "u", agent: "g" });
  const r = await c.call("fs.ls", { uri: "hippo://resources" });
  assert.deepEqual(r.echo, { uri: "hippo://resources" });
  assert.equal(last.method, "POST");
  assert.equal(last.path, "/api/v1/fs.ls");
  assert.equal(last.headers["x-api-key"], "k");
  assert.equal(last.headers["x-hippo-account"], "a");
  assert.equal(last.headers["x-hippo-user"], "u");
  assert.equal(last.headers["x-hippo-agent"], "g");
});

test("undefined / null 参数被丢弃", async () => {
  await new HippoClient({ baseUrl: url }).call("fs.ls", { uri: undefined, a: null, recursive: true });
  assert.deepEqual(last.body, { recursive: true });
});

test("方法对应的 op 名", async () => {
  const c = new HippoClient({ baseUrl: url });
  const cases = [
    [() => c.status(), "system.status"],
    [() => c.read("hippo://x"), "content.read"],
    [() => c.find("q"), "search.find"],
    [() => c.sessionAddMessage("s", "user", { content: "hi" }), "sessions.add_message"],
    [() => c.taskGet("t"), "tasks.get"],
    [() => c.compile("hippo://x"), "compile"],
    [() => c.botChat("hi"), "bot.chat"],
  ];
  for (const [fn, op] of cases) {
    await fn();
    assert.equal(last.path, "/api/v1/" + op);
  }
});

test("compile / botChat 参数名", async () => {
  const c = new HippoClient({ baseUrl: url });
  await c.compile("hippo://resources/a", false);
  assert.deepEqual(last.body, { uri: "hippo://resources/a", wait: false });
  await c.compile();
  assert.deepEqual(last.body, {});
  await c.botChat("你好", { session_id: "s1", max_steps: 2 });
  assert.deepEqual(last.body, { message: "你好", session_id: "s1", max_steps: 2 });
  await c.botChat("你好");
  assert.deepEqual(last.body, { message: "你好" });
});

test("服务端错误 -> HippoError", async () => {
  await assert.rejects(new HippoClient({ baseUrl: url }).call("boom"), (e) => {
    assert.ok(e instanceof HippoError);
    assert.equal(e.code, "NOT_FOUND");
    assert.equal(e.message, "不存在");
    assert.equal(e.httpStatus, 404);
    return true;
  });
});

test("响应不是 JSON -> BAD_RESPONSE", async () => {
  await assert.rejects(new HippoClient({ baseUrl: url }).call("garbage"), (e) => e instanceof HippoError && e.code === "BAD_RESPONSE");
});

test("连接失败 -> CONNECTION_ERROR", async () => {
  await assert.rejects(
    new HippoClient({ baseUrl: "http://127.0.0.1:1", timeoutMs: 2000 }).status(),
    (e) => e instanceof HippoError && e.code === "CONNECTION_ERROR",
  );
});
