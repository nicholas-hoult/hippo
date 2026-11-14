// 联调测试：对真实 hippo-server（hash embedding、临时目录）跑完整流程。
// 找不到 hippo-server 二进制时整组跳过（可用 HIPPO_SERVER_BIN 指定路径）。
// compile / botChat 对真实服务端断言：botChat 不带 --with-bot 时 404，带 --with-bot 时可用。
import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { HippoClient, HippoError } from "../dist/index.js";
import { API_KEY, serverBinExists, startServer } from "./_server.mjs";

describe("联调", { skip: serverBinExists() ? false : "找不到 hippo-server 二进制" }, () => {
  let srv;
  let c;

  before(async () => {
    srv = await startServer();
    c = new HippoClient({ baseUrl: srv.url, apiKey: API_KEY });
  });
  after(async () => {
    if (srv) await srv.stop();
  });

  test("health / status", async () => {
    assert.equal((await c.health()).status, "ok");
    const st = await c.status();
    assert.equal(st.embedding, "hash:512");
    assert.equal(st.role, "root");
  });

  test("鉴权失败", async () => {
    await assert.rejects(new HippoClient({ baseUrl: srv.url }).status(), (e) => e instanceof HippoError && e.code === "UNAUTHENTICATED" && e.httpStatus === 401);
    await assert.rejects(new HippoClient({ baseUrl: srv.url, apiKey: "wrong" }).status(), (e) => e.code === "UNAUTHENTICATED");
  });

  test("资源流程：写入 -> find/search -> read/ls/rm", async () => {
    const r = await c.addResource("hippo 是 Agent 上下文数据库。banana apple orange", { name: "fruit.md" });
    assert.equal(r.status, "done");
    const uri = r.root_uri;
    assert.equal(uri, "hippo://resources/fruit.md");

    assert.ok((await c.find("banana")).resources.some((h) => h.uri === uri));
    assert.ok((await c.search("banana")).resources.some((h) => h.uri === uri));

    assert.match(await c.read(uri), /banana/);
    assert.equal(await c.read(uri, { offset: 0, limit: 5 }), "hippo");
    assert.ok(await c.abstract("hippo://resources"));
    assert.equal(typeof (await c.overview("hippo://resources")), "string");

    assert.ok((await c.ls("hippo://resources")).some((n) => n.uri === uri));
    assert.ok((await c.ls("hippo://resources", { simple: true })).includes(uri));
    assert.ok((await c.tree("hippo://resources")).some((n) => n.rel_path === "fruit.md"));
    assert.equal((await c.stat(uri)).is_dir, false);

    assert.ok((await c.grep("banana", { uri: "hippo://resources" })).length > 0);
    assert.ok((await c.glob("*.md", { uri: "hippo://resources" })).includes(uri));

    await c.mkdir("hippo://resources/dir1");
    await c.write("hippo://resources/dir1/a.md", "第一行");
    await c.write("hippo://resources/dir1/a.md", "，第二行", "append");
    assert.equal(await c.read("hippo://resources/dir1/a.md"), "第一行，第二行");
    await c.mv("hippo://resources/dir1/a.md", "hippo://resources/dir1/b.md");
    assert.equal(await c.read("hippo://resources/dir1/b.md"), "第一行，第二行");

    await c.link(uri, "hippo://resources/dir1/b.md", "测试");
    assert.ok(JSON.stringify(await c.relations(uri)).includes("dir1/b.md"));
    assert.equal((await c.unlink(uri, "hippo://resources/dir1/b.md")).removed, 1);

    assert.equal((await c.rm(uri)).removed, 1);
    await assert.rejects(c.read(uri), (e) => e instanceof HippoError && e.code === "NOT_FOUND" && e.httpStatus === 404);
    await c.rm("hippo://resources/dir1", true);
  });

  test("异步添加资源 + 任务查询", async () => {
    const r = await c.addResource("异步资源 kiwi", { name: "async.md", wait: false });
    assert.equal(r.status, "accepted");
    assert.equal((await c.wait(30)).idle, true);
    assert.ok(Array.isArray(await c.taskList()));
    try {
      assert.ok("status" in (await c.taskGet(r.task_id)));
    } catch (e) {
      // 任务可能已被回收
      assert.ok(e instanceof HippoError && e.code === "NOT_FOUND");
    }
    assert.ok((await c.ls("hippo://resources")).some((n) => n.uri === "hippo://resources/async.md"));
    await c.rm("hippo://resources/async.md");
  });

  test("会话流程", async () => {
    const s = await c.sessionCreate("ts-sdk-s1");
    assert.equal(s.session_id, "ts-sdk-s1");
    assert.equal((await c.sessionAddMessage("ts-sdk-s1", "user", { content: "我喜欢吃苹果" })).message_count, 1);
    await c.sessionAddMessage("ts-sdk-s1", "assistant", { parts: [{ type: "text", text: "好的，记住了" }] });
    const got = await c.sessionGet("ts-sdk-s1");
    assert.deepEqual(got.messages.map((m) => m.role), ["user", "assistant"]);
    assert.ok((await c.sessionList()).some((x) => x.session_id === "ts-sdk-s1"));
    await c.sessionUsed("ts-sdk-s1", { contexts: ["hippo://resources"] });
    await c.search("苹果", { session_id: "ts-sdk-s1" });

    const cm = await c.sessionCommit("ts-sdk-s1", true);
    assert.equal(cm.status, "committed");
    assert.equal(cm.archived, 2);

    assert.equal((await c.sessionDelete("ts-sdk-s1")).deleted, "ts-sdk-s1");
    await assert.rejects(c.sessionGet("ts-sdk-s1"), (e) => e.code === "NOT_FOUND");
  });

  test("异步提交会话", async () => {
    const { session_id } = await c.sessionCreate();
    await c.sessionAddMessage(session_id, "user", { content: "我住在上海" });
    const cm = await c.sessionCommit(session_id);
    assert.equal(cm.status, "accepted");
    assert.ok(cm.task_id);
    assert.equal((await c.wait(30)).idle, true);
  });

  test("参数错误 / 未知 op", async () => {
    await assert.rejects(c.call("fs.mkdir", {}), (e) => e.code === "INVALID_ARGUMENT");
    await assert.rejects(c.call("no.such.op"), (e) => e.code === "INVALID_ARGUMENT");
  });

  test("botChat 不带 --with-bot 时 404", async () => {
    await assert.rejects(c.botChat("hi"), (e) => {
      assert.ok(e instanceof HippoError);
      assert.equal(e.code, "NOT_FOUND");
      assert.equal(e.httpStatus, 404);
      assert.match(e.message, /--with-bot/);
      return true;
    });
  });
});

// 服务端以 --with-bot 启动。测试服务没配 VLM，所以 bot 的 answer 为 null。
describe("联调：compile 与 bot（--with-bot）", { skip: serverBinExists() ? false : "找不到 hippo-server 二进制" }, () => {
  let srv;
  let c;

  before(async () => {
    srv = await startServer({ withBot: true });
    c = new HippoClient({ baseUrl: srv.url, apiKey: API_KEY });
  });
  after(async () => {
    if (srv) await srv.stop();
  });

  test("compile", async () => {
    await c.mkdir("hippo://resources/cmp");
    await c.addResource("banana apple 水果清单", { name: "a.md", parent: "hippo://resources/cmp" });
    await c.addResource("carrot potato 蔬菜清单", { name: "b.md", parent: "hippo://resources/cmp" });
    const r = await c.compile("hippo://resources/cmp");
    assert.equal(r.files, 2);
    assert.deepEqual(r.failed, []);
    assert.ok(r.dirs >= 1);

    const a = await c.compile("hippo://resources/cmp", false);
    assert.equal(a.status, "accepted");
    assert.ok(a.task_id);
    assert.equal((await c.wait(30)).idle, true);

    await assert.rejects(c.compile("hippo://resources/nodir"), (e) => e instanceof HippoError && e.code === "NOT_FOUND");
  });

  test("compile 需要 key", async () => {
    await assert.rejects(new HippoClient({ baseUrl: srv.url }).compile(), (e) => e.code === "UNAUTHENTICATED");
  });

  test("botChat", async () => {
    const r = await c.addResource("pineapple 是一种热带水果", { name: "bot-doc.md" });
    const first = await c.botChat("pineapple 是什么");
    assert.equal(typeof first.session_id, "string");
    assert.ok(first.session_id);
    assert.equal(first.answer, null); // 未配 VLM
    assert.ok(first.sources.includes(r.root_uri));
    const sid = first.session_id;
    const n1 = (await c.sessionGet(sid)).message_count;

    // 用返回的 session_id 再聊一轮：会话被续接
    const second = await c.botChat("再说说 pineapple", { session_id: sid, max_steps: 2 });
    assert.equal(second.session_id, sid);
    assert.ok((await c.sessionGet(sid)).message_count > n1);

    await assert.rejects(c.botChat("hi", { session_id: "no-such-session" }), (e) => e.code === "NOT_FOUND");
  });
});
