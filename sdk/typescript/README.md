# hippo-sdk（TypeScript）

Hippo HTTP API 的薄封装。零运行时依赖，使用全局 `fetch`，Node 18+。

## 安装

```bash
cd sdk/typescript && npm install && npm run build   # 产物在 dist/
npm install ./sdk/typescript                         # 在你的项目里引用
```

## 示例

```ts
import { HippoClient } from "hippo-sdk";

const c = new HippoClient({ baseUrl: "http://127.0.0.1:PORT", apiKey: "<root_api_key>" });
await c.addResource("hippo 是 Agent 上下文数据库", { name: "intro.md" });
console.log((await c.find("上下文数据库")).resources[0].uri);
console.log(await c.read("hippo://resources/intro.md"));
```

方法名是服务端 op 的 camelCase 写法（`ls` -> `fs.ls`、`find` -> `search.find`、`sessionCommit` -> `sessions.commit` ...）：
必填参数按位置传，可选参数放在最后的对象里，键名与服务端参数名一致（snake_case，如 `target_uri`、`node_limit`）。
没有封装的 op 用 `c.call("op.name", {...})`。

构造选项：`baseUrl`、`apiKey`、`account`、`user`、`agent`（对应请求头 `X-API-Key`、`X-Hippo-Account/User/Agent`）、`timeoutMs`。

## compile 与内置 Bot

```ts
await c.compile("hippo://resources");              // {files: 2, dirs: 1, failed: []}，需要 admin / root
await c.compile("hippo://resources", false);       // {status: "accepted", task_id}，之后用 c.wait() / c.taskGet()

const r = await c.botChat("pineapple 是什么");      // 不传 session_id 则新建会话
await c.botChat("再说说", { session_id: r.session_id, max_steps: 4 }); // 续接会话，max_steps 取 1~8，默认 4
// 返回 {session_id, answer, steps, sources}；服务端没配 VLM 时 answer 为 null，sources 是检索到的 URI
```

**`botChat` 需要服务端以 `hippo-server --with-bot` 启动**，否则抛 `HippoError`（`code === "NOT_FOUND"`、`httpStatus === 404`）。

## 错误处理

服务端错误、连接失败、响应不是合法 JSON 都抛 `HippoError`，带 `code`、`message`、`httpStatus`：

```ts
import { HippoError } from "hippo-sdk";

try {
  await c.read("hippo://resources/nope");
} catch (e) {
  if (e instanceof HippoError) console.log(e.code, e.message, e.httpStatus); // NOT_FOUND 不存在: ... 404
}
```

本地错误码：`CONNECTION_ERROR`、`BAD_RESPONSE`。

## 测试

```bash
cd sdk/typescript
npm install        # 仅安装开发依赖 typescript
npm test           # tsc 编译（同时做类型检查），再用 node:test 跑 test/*.test.mjs
```

`client.test.mjs` 用本地假服务，不需要 hippo-server。`integration.test.mjs` 会启动
`dist/bin/hippo-server`（一份不带、一份带 `--with-bot`；临时 `HIPPO_HOME`、随机端口、hash embedding），结束后自动关闭；
二进制在别处时设 `HIPPO_SERVER_BIN`，找不到则跳过。
