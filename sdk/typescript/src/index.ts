/**
 * Hippo HTTP API 的薄封装：零运行时依赖，使用全局 fetch（Node 18+ / 浏览器）。
 *
 * 协议（以 crates/cli/src/bin/server.rs 为准）：
 *   POST {baseUrl}/api/v1/<op>，请求体为 JSON 参数
 *   请求头 X-API-Key、X-Hippo-Account / X-Hippo-User / X-Hippo-Agent
 *   成功：{"status":"ok","result":...}
 *   失败：{"status":"error","error":{"code":...,"message":...}}
 *
 * 约定：方法名是 op 的 camelCase 写法，必填参数按位置传，可选参数放在 opts 对象里；
 * opts 的键名与服务端参数名完全一致（snake_case），原样透传。
 */

export type Json = any;

/** 服务端错误，或网络 / 协议层错误。`message` 是服务端的原始描述，`code` 是错误码。 */
export class HippoError extends Error {
  /** 服务端错误码（NOT_FOUND、INVALID_ARGUMENT ...）；本地错误为 CONNECTION_ERROR / BAD_RESPONSE。 */
  readonly code: string;
  /** HTTP 状态码，没有响应时为 undefined。 */
  readonly httpStatus?: number;

  constructor(code: string, message: string, httpStatus?: number) {
    super(message);
    this.name = "HippoError";
    this.code = code;
    this.httpStatus = httpStatus;
  }
}

export interface HippoClientOptions {
  /** 默认 http://127.0.0.1:1933 */
  baseUrl?: string;
  apiKey?: string;
  account?: string;
  user?: string;
  agent?: string;
  /** 单次请求超时，毫秒，默认 60000 */
  timeoutMs?: number;
}

export interface LsOptions {
  recursive?: boolean;
  simple?: boolean;
  node_limit?: number;
}

export interface TreeOptions {
  level_limit?: number;
  node_limit?: number;
}

export interface ReadOptions {
  offset?: number;
  limit?: number;
}

export interface AddResourceOptions {
  name?: string;
  parent?: string;
  to?: string;
  reason?: string;
  /** 多文件导入：[{rel: 相对路径, content: 文本}] */
  files?: Array<{ rel: string; content: string }>;
  /** false 时立即返回 {status:"accepted", task_id} */
  wait?: boolean;
}

export interface FindOptions {
  target_uri?: string;
  limit?: number;
  score_threshold?: number;
  context_type?: string;
  include_dirs?: boolean;
}

export interface SearchOptions extends FindOptions {
  /** 带上会话上下文检索 */
  session_id?: string;
}

export interface GrepOptions {
  uri?: string;
  case_insensitive?: boolean;
  node_limit?: number;
}

export interface GlobOptions {
  uri?: string;
  node_limit?: number;
}

export interface AddMessageOptions {
  /** 纯文本内容；与 parts 二选一 */
  content?: string;
  parts?: Array<Record<string, Json>>;
}

export class HippoClient {
  readonly baseUrl: string;
  private readonly headers: Record<string, string>;
  private readonly timeoutMs: number;

  constructor(opts: HippoClientOptions = {}) {
    this.baseUrl = (opts.baseUrl ?? "http://127.0.0.1:1933").replace(/\/+$/, "");
    this.timeoutMs = opts.timeoutMs ?? 60_000;
    const h: Record<string, string> = { "Content-Type": "application/json", Accept: "application/json" };
    if (opts.apiKey) h["X-API-Key"] = opts.apiKey;
    if (opts.account) h["X-Hippo-Account"] = opts.account;
    if (opts.user) h["X-Hippo-User"] = opts.user;
    if (opts.agent) h["X-Hippo-Agent"] = opts.agent;
    this.headers = h;
  }

  // ── 通用入口 ──

  /** 调用任意 op（如 "fs.ls"），返回 result 字段；出错抛 HippoError。undefined / null 参数会被丢弃。 */
  async call<T = Json>(op: string, params: Record<string, Json> = {}): Promise<T> {
    const url = `${this.baseUrl}/api/v1/${op.replace(/^\/+|\/+$/g, "")}`;
    const body = JSON.stringify(params, (_k, v) => (v === null ? undefined : v));
    let resp: Response;
    let text: string;
    try {
      resp = await fetch(url, {
        method: "POST",
        headers: this.headers,
        body,
        signal: AbortSignal.timeout(this.timeoutMs),
      });
      text = await resp.text();
    } catch (e) {
      throw new HippoError("CONNECTION_ERROR", `无法连接 ${this.baseUrl}: ${(e as Error).message}`);
    }
    let data: Json;
    try {
      data = JSON.parse(text);
    } catch {
      throw new HippoError("BAD_RESPONSE", `响应不是合法 JSON（HTTP ${resp.status}）`, resp.status);
    }
    if (data === null || typeof data !== "object") {
      throw new HippoError("BAD_RESPONSE", `响应格式异常（HTTP ${resp.status}）`, resp.status);
    }
    if (data.status === "ok") return data.result as T;
    const err = data.error ?? {};
    throw new HippoError(String(err.code ?? "UNKNOWN"), String(err.message ?? ""), resp.status);
  }

  // ── 系统 / 任务 ──

  health(): Promise<Json> {
    return this.call("system.health");
  }
  status(): Promise<Json> {
    return this.call("system.status");
  }
  taskGet(task_id: string): Promise<Json> {
    return this.call("tasks.get", { task_id });
  }
  taskList(): Promise<Json[]> {
    return this.call("tasks.list");
  }
  /** 等待后台任务跑完（system.wait），返回 {idle}。timeout 单位秒。 */
  wait(timeout?: number): Promise<{ idle: boolean }> {
    return this.call("system.wait", { timeout });
  }

  // ── 文件系统 ──

  ls(uri?: string, opts: LsOptions = {}): Promise<Json> {
    return this.call("fs.ls", { uri, ...opts });
  }
  tree(uri?: string, opts: TreeOptions = {}): Promise<Json[]> {
    return this.call("fs.tree", { uri, ...opts });
  }
  stat(uri: string): Promise<Json> {
    return this.call("fs.stat", { uri });
  }
  mkdir(uri: string): Promise<Json> {
    return this.call("fs.mkdir", { uri });
  }
  rm(uri: string, recursive?: boolean): Promise<Json> {
    return this.call("fs.rm", { uri, recursive });
  }
  mv(from_uri: string, to_uri: string): Promise<Json> {
    return this.call("fs.mv", { from_uri, to_uri });
  }

  // ── 内容 ──

  read(uri: string, opts: ReadOptions = {}): Promise<string> {
    return this.call("content.read", { uri, ...opts });
  }
  abstract(uri: string): Promise<string> {
    return this.call("content.abstract", { uri });
  }
  overview(uri: string): Promise<string> {
    return this.call("content.overview", { uri });
  }
  /** 写入文件；mode 为 "append" 时追加，默认覆盖。 */
  write(uri: string, content: string, mode?: "append" | "overwrite"): Promise<Json> {
    return this.call("content.write", { uri, content, mode });
  }

  // ── 资源 / 技能 ──

  /** 添加文本资源；用 opts.files 做多文件导入时 text 可传 undefined。 */
  addResource(text: string | undefined, opts: AddResourceOptions = {}): Promise<Json> {
    return this.call("resources.add", { text, ...opts });
  }
  addSkill(data: string): Promise<Json> {
    return this.call("skills.add", { data });
  }

  // ── 检索 ──

  find(query: string, opts: FindOptions = {}): Promise<Json> {
    return this.call("search.find", { query, ...opts });
  }
  /** 带会话上下文的检索；不传 session_id 时与 find 等价。 */
  search(query: string, opts: SearchOptions = {}): Promise<Json> {
    return this.call("search.search", { query, ...opts });
  }
  grep(pattern: string, opts: GrepOptions = {}): Promise<Json> {
    return this.call("search.grep", { pattern, ...opts });
  }
  glob(pattern: string, opts: GlobOptions = {}): Promise<string[]> {
    return this.call("search.glob", { pattern, ...opts });
  }

  // ── 关联 ──

  link(from_uri: string, to_uris: string | string[], reason?: string): Promise<Json> {
    return this.call("relations.link", { from_uri, to_uris, reason });
  }
  unlink(from_uri: string, to_uri: string): Promise<Json> {
    return this.call("relations.unlink", { from_uri, to_uri });
  }
  relations(uri: string): Promise<Json> {
    return this.call("relations.list", { uri });
  }

  // ── 会话 ──

  sessionCreate(session_id?: string): Promise<Json> {
    return this.call("sessions.create", { session_id });
  }
  sessionList(): Promise<Json[]> {
    return this.call("sessions.list");
  }
  sessionGet(session_id: string): Promise<Json> {
    return this.call("sessions.get", { session_id });
  }
  sessionDelete(session_id: string): Promise<Json> {
    return this.call("sessions.delete", { session_id });
  }
  sessionAddMessage(session_id: string, role: string, opts: AddMessageOptions): Promise<Json> {
    return this.call("sessions.add_message", { session_id, role, ...opts });
  }
  sessionUsed(session_id: string, opts: { contexts?: string[]; skill?: string } = {}): Promise<Json> {
    return this.call("sessions.used", { session_id, ...opts });
  }
  /** 提交会话（归档 + 提取记忆）。wait=true 同步等待提取完成，默认异步返回 task_id。 */
  sessionCommit(session_id: string, wait?: boolean): Promise<Json> {
    return this.call("sessions.commit", { session_id, wait });
  }

  // ── 对话 ──

  chatAsk(query: string, opts: { session_id?: string; limit?: number } = {}): Promise<Json> {
    return this.call("chat.ask", { query, ...opts });
  }

  // ── 编译 / 内置 Bot ──

  /**
   * 编译目录（默认 hippo://resources），需要 admin / root。
   * 同步返回 {files, dirs, failed}；wait=false 时返回 {status:"accepted", task_id}。
   */
  compile(uri?: string, wait?: boolean): Promise<Json> {
    return this.call("compile", { uri, wait });
  }
  /**
   * 与内置 Bot 对话，返回 {session_id, answer, steps, sources}。
   * 不传 session_id 则新建会话；max_steps 取值 1~8，默认 4。
   * 服务端必须以 --with-bot 启动，否则抛 HippoError(code="NOT_FOUND", httpStatus=404)。
   * 没配 VLM 时 answer 为 null，sources 仍有检索到的 URI。
   */
  botChat(message: string, opts: { session_id?: string; max_steps?: number } = {}): Promise<Json> {
    return this.call("bot.chat", { message, ...opts });
  }
}
