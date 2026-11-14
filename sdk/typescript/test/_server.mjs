// 联调测试用：起一个临时 hippo-server（hash embedding、随机端口、临时 HIPPO_HOME）。
// 二进制路径取环境变量 HIPPO_SERVER_BIN，默认仓库内 dist/bin/hippo-server。
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const API_KEY = "test-root-key";

export function serverBin() {
  const here = dirname(fileURLToPath(import.meta.url));
  return process.env.HIPPO_SERVER_BIN || resolve(here, "..", "..", "..", "dist", "bin", "hippo-server");
}

export function serverBinExists() {
  return existsSync(serverBin());
}

function freePort() {
  return new Promise((res, rej) => {
    const s = createServer();
    s.listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => res(port));
    });
    s.on("error", rej);
  });
}

export async function startServer({ withBot = false } = {}) {
  const home = mkdtempSync(join(tmpdir(), "hippo-sdk-test-"));
  const port = await freePort();
  const url = `http://127.0.0.1:${port}`;
  writeFileSync(
    join(home, "hippo.conf"),
    JSON.stringify({ embedding: { provider: "hash", dimension: 512 }, server: { root_api_key: API_KEY } }),
  );
  const proc = spawn(serverBin(), ["--port", String(port), ...(withBot ? ["--with-bot"] : [])], {
    env: { ...process.env, HIPPO_HOME: home },
    stdio: "ignore",
  });
  let exited = false;
  proc.on("exit", () => (exited = true));
  const stop = async () => {
    if (!exited) {
      const done = new Promise((r) => proc.once("exit", r));
      proc.kill("SIGTERM");
      const timer = setTimeout(() => proc.kill("SIGKILL"), 5000);
      await done;
      clearTimeout(timer);
    }
    rmSync(home, { recursive: true, force: true });
  };
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (exited) throw new Error("hippo-server 提前退出");
    try {
      const r = await fetch(url + "/health");
      if (r.ok) return { url, stop };
    } catch {
      await new Promise((r) => setTimeout(r, 100));
    }
  }
  await stop();
  throw new Error("hippo-server 启动超时");
}
