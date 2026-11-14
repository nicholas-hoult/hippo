"""联调测试：对真实 hippo-server（hash embedding、临时目录）跑完整流程。

找不到 hippo-server 二进制时整组跳过（可用 HIPPO_SERVER_BIN 指定路径）。
compile / bot_chat 对真实服务端断言：bot_chat 不带 --with-bot 时 404，带 --with-bot 时可用。
"""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _server import API_KEY, TempServer, server_bin  # noqa: E402
from hippo_sdk import HippoClient, HippoError  # noqa: E402


@unittest.skipUnless(os.path.exists(server_bin()), "找不到 hippo-server 二进制")
class IntegrationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.srv = TempServer()
        cls.srv.start()
        cls.c = HippoClient(cls.srv.url, api_key=API_KEY)

    @classmethod
    def tearDownClass(cls):
        cls.srv.stop()

    def test_00_health_status(self):
        self.assertEqual(self.c.health()["status"], "ok")
        st = self.c.status()
        self.assertEqual(st["embedding"], "hash:512")
        self.assertEqual(st["role"], "root")

    def test_01_auth(self):
        with self.assertRaises(HippoError) as cm:
            HippoClient(self.srv.url).status()
        self.assertEqual(cm.exception.code, "UNAUTHENTICATED")
        self.assertEqual(cm.exception.http_status, 401)
        with self.assertRaises(HippoError) as cm:
            HippoClient(self.srv.url, api_key="wrong").status()
        self.assertEqual(cm.exception.code, "UNAUTHENTICATED")

    def test_02_resource_flow(self):
        r = self.c.add_resource("hippo 是 Agent 上下文数据库。banana apple orange", name="fruit.md")
        self.assertEqual(r["status"], "done")
        uri = r["root_uri"]
        self.assertEqual(uri, "hippo://resources/fruit.md")

        # 检索
        hits = self.c.find("banana")["resources"]
        self.assertIn(uri, [h["uri"] for h in hits])
        hits = self.c.search("banana")["resources"]
        self.assertIn(uri, [h["uri"] for h in hits])

        # 读取
        self.assertIn("banana", self.c.read(uri))
        self.assertEqual(self.c.read(uri, offset=0, limit=5), "hippo")
        self.assertTrue(self.c.abstract("hippo://resources"))  # 目录摘要可读
        self.assertIsInstance(self.c.overview("hippo://resources"), str)

        # 文件系统
        self.assertIn(uri, [n["uri"] for n in self.c.ls("hippo://resources")])
        self.assertIn(uri, self.c.ls("hippo://resources", simple=True))
        self.assertIn("fruit.md", [n["rel_path"] for n in self.c.tree("hippo://resources")])
        st = self.c.stat(uri)
        self.assertFalse(st["is_dir"])

        # grep / glob
        self.assertTrue(any(m for m in self.c.grep("banana", "hippo://resources")))
        self.assertIn(uri, self.c.glob("*.md", "hippo://resources"))

        # write / mkdir / mv
        self.c.mkdir("hippo://resources/dir1")
        self.c.write("hippo://resources/dir1/a.md", "第一行")
        self.c.write("hippo://resources/dir1/a.md", "，第二行", mode="append")
        self.assertEqual(self.c.read("hippo://resources/dir1/a.md"), "第一行，第二行")
        self.c.mv("hippo://resources/dir1/a.md", "hippo://resources/dir1/b.md")
        self.assertEqual(self.c.read("hippo://resources/dir1/b.md"), "第一行，第二行")

        # 关联
        self.c.link(uri, "hippo://resources/dir1/b.md", reason="测试")
        rels = self.c.relations(uri)
        self.assertTrue(any("dir1/b.md" in str(x) for x in rels))
        self.assertEqual(self.c.unlink(uri, "hippo://resources/dir1/b.md")["removed"], 1)

        # 删除
        self.assertEqual(self.c.rm(uri)["removed"], 1)
        with self.assertRaises(HippoError) as cm:
            self.c.read(uri)
        self.assertEqual(cm.exception.code, "NOT_FOUND")
        self.assertEqual(cm.exception.http_status, 404)
        self.c.rm("hippo://resources/dir1", recursive=True)

    def test_03_add_resource_async_task(self):
        r = self.c.add_resource("异步资源 kiwi", name="async.md", wait=False)
        self.assertEqual(r["status"], "accepted")
        self.assertTrue(self.c.wait(30)["idle"])
        self.assertIsInstance(self.c.task_list(), list)
        # 任务可能已被回收，只要求：查到则带 id，查不到则是 NOT_FOUND
        try:
            t = self.c.task_get(r["task_id"])
            self.assertIn("status", t)
        except HippoError as e:
            self.assertEqual(e.code, "NOT_FOUND")
        self.assertIn("hippo://resources/async.md", [n["uri"] for n in self.c.ls("hippo://resources")])
        self.c.rm("hippo://resources/async.md")

    def test_04_session_flow(self):
        s = self.c.session_create("py-sdk-s1")
        self.assertEqual(s["session_id"], "py-sdk-s1")
        m = self.c.session_add_message("py-sdk-s1", "user", "我喜欢吃苹果")
        self.assertEqual(m["message_count"], 1)
        self.c.session_add_message("py-sdk-s1", "assistant", parts=[{"type": "text", "text": "好的，记住了"}])
        got = self.c.session_get("py-sdk-s1")
        self.assertEqual([x["role"] for x in got["messages"]], ["user", "assistant"])
        self.assertIn("py-sdk-s1", [x["session_id"] for x in self.c.session_list()])
        self.c.session_used("py-sdk-s1", contexts=["hippo://resources"])
        # 带会话上下文的检索不应报错
        self.c.search("苹果", session_id="py-sdk-s1")

        c = self.c.session_commit("py-sdk-s1", wait=True)
        self.assertEqual(c["status"], "committed")
        self.assertEqual(c["archived"], 2)

        self.assertEqual(self.c.session_delete("py-sdk-s1")["deleted"], "py-sdk-s1")
        with self.assertRaises(HippoError) as cm:
            self.c.session_get("py-sdk-s1")
        self.assertEqual(cm.exception.code, "NOT_FOUND")

    def test_05_session_commit_async(self):
        sid = self.c.session_create()["session_id"]
        self.c.session_add_message(sid, "user", "我住在上海")
        c = self.c.session_commit(sid)
        self.assertEqual(c["status"], "accepted")
        self.assertTrue(c["task_id"])
        self.assertTrue(self.c.wait(30)["idle"])

    def test_06_invalid_arguments(self):
        with self.assertRaises(HippoError) as cm:
            self.c.call("fs.mkdir", {})
        self.assertEqual(cm.exception.code, "INVALID_ARGUMENT")
        with self.assertRaises(HippoError) as cm:
            self.c.call("no.such.op")
        self.assertEqual(cm.exception.code, "INVALID_ARGUMENT")

    def test_07_bot_chat_disabled_without_with_bot(self):
        with self.assertRaises(HippoError) as cm:
            self.c.bot_chat("hi")
        self.assertEqual(cm.exception.code, "NOT_FOUND")
        self.assertEqual(cm.exception.http_status, 404)
        self.assertIn("--with-bot", cm.exception.message)


@unittest.skipUnless(os.path.exists(server_bin()), "找不到 hippo-server 二进制")
class CompileAndBotTest(unittest.TestCase):
    """服务端以 --with-bot 启动。测试服务没配 VLM，所以 bot 的 answer 为 None。"""

    @classmethod
    def setUpClass(cls):
        cls.srv = TempServer(with_bot=True)
        cls.srv.start()
        cls.c = HippoClient(cls.srv.url, api_key=API_KEY)

    @classmethod
    def tearDownClass(cls):
        cls.srv.stop()

    def test_compile(self):
        self.c.mkdir("hippo://resources/cmp")
        self.c.add_resource("banana apple 水果清单", name="a.md", parent="hippo://resources/cmp")
        self.c.add_resource("carrot potato 蔬菜清单", name="b.md", parent="hippo://resources/cmp")
        r = self.c.compile("hippo://resources/cmp")
        self.assertEqual(r["files"], 2)
        self.assertEqual(r["failed"], [])
        self.assertGreaterEqual(r["dirs"], 1)

        # 异步：立即返回 task_id，等任务跑完
        r = self.c.compile("hippo://resources/cmp", wait=False)
        self.assertEqual(r["status"], "accepted")
        self.assertTrue(r["task_id"])
        self.assertTrue(self.c.wait(30)["idle"])

        # 目录不存在 -> 错误
        with self.assertRaises(HippoError) as cm:
            self.c.compile("hippo://resources/nodir")
        self.assertEqual(cm.exception.code, "NOT_FOUND")

    def test_compile_requires_admin_key(self):
        with self.assertRaises(HippoError) as cm:
            HippoClient(self.srv.url).compile()
        self.assertEqual(cm.exception.code, "UNAUTHENTICATED")

    def test_bot_chat(self):
        r = self.c.add_resource("pineapple 是一种热带水果", name="bot-doc.md")
        doc_uri = r["root_uri"]

        first = self.c.bot_chat("pineapple 是什么")
        self.assertIsInstance(first["session_id"], str)
        self.assertTrue(first["session_id"])
        self.assertIsNone(first["answer"])  # 未配 VLM
        self.assertIn(doc_uri, first["sources"])
        sid = first["session_id"]
        n1 = self.c.session_get(sid)["message_count"]

        # 用返回的 session_id 再聊一轮：会话被续接
        second = self.c.bot_chat("再说说 pineapple", session_id=sid, max_steps=2)
        self.assertEqual(second["session_id"], sid)
        self.assertGreater(self.c.session_get(sid)["message_count"], n1)

        # 不存在的会话
        with self.assertRaises(HippoError) as cm:
            self.c.bot_chat("hi", session_id="no-such-session")
        self.assertEqual(cm.exception.code, "NOT_FOUND")


if __name__ == "__main__":
    unittest.main()
