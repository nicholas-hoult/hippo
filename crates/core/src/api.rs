//! 统一 RPC 入口：HTTP 服务、CLI 本地模式、GUI 都走 `call(engine, ctx, op, args)`。
//! 参数与结果都是 JSON；错误带 code，服务端据此映射 HTTP 状态。

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::memory::Msg;
use crate::resource::AddResource;
use crate::retrieve::FindReq;
use crate::space::{NodeInfo, Space, WriteOpts};
use crate::tenancy::{Ctx, Role};
use crate::uri;
use crate::util::iso;
use serde_json::{Value, json};
use std::sync::Arc;

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty())
}
fn req<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    s(a, k).ok_or_else(|| Error::invalid(format!("缺少参数 {k}")))
}
fn flag(a: &Value, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}
fn num(a: &Value, k: &str, d: usize) -> usize {
    a.get(k).and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(d)
}
fn uri_arg(sp: &Space, ctx: &Ctx, a: &Value, k: &str) -> Result<String> {
    let u = uri::normalize(req(a, k)?)?;
    sp.check_for(ctx, &u)?;
    Ok(u)
}

pub fn info_json(n: &NodeInfo) -> Value {
    json!({"uri": n.uri, "name": n.name, "is_dir": n.is_dir, "size": n.size, "mod_time": iso(n.updated), "abstract": n.abstract_})
}

fn check_session(sp: &Space, ctx: &Ctx, id: &str) -> Result<()> {
    if ctx.role == Role::User && sp.session_owner(id)? != ctx.user {
        return Err(Error::denied("不是你的会话"));
    }
    Ok(())
}

fn mask(v: &mut Value) {
    if let Value::Object(m) = v {
        for (k, x) in m.iter_mut() {
            if k.contains("key") && x.as_str().is_some_and(|s| !s.is_empty()) {
                *x = json!("***");
            } else {
                mask(x);
            }
        }
    }
}

pub fn call(engine: &Arc<Engine>, ctx: &Ctx, op: &str, a: &Value) -> Result<Value> {
    ctx.validate()?;
    // 不需要 space 的操作
    match op {
        "system.health" => return Ok(json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")})),
        "tasks.get" => {
            let id = req(a, "task_id")?;
            return engine.task(id).map(|t| t.to_json()).ok_or_else(|| Error::not_found(format!("任务不存在: {id}")));
        }
        "tasks.list" => return Ok(json!(engine.tasks().iter().map(|t| t.to_json()).collect::<Vec<_>>())),
        "system.wait" => {
            let ok = engine.wait_tasks(a.get("timeout").and_then(|v| v.as_u64()).unwrap_or(60));
            return Ok(json!({"idle": ok}));
        }
        "config.get" => {
            ctx.require_root()?;
            let mut v = serde_json::to_value(&*engine.cfg)?;
            mask(&mut v);
            return Ok(v);
        }
        _ if op.starts_with("admin.") => return admin(engine, ctx, op, a),
        _ => {}
    }
    let sp = engine.space(&ctx.account)?;
    match op {
        "system.status" => {
            let mut st = sp.stats()?;
            st["account"] = json!(ctx.account);
            st["user"] = json!(ctx.user);
            st["role"] = json!(ctx.role.as_str());
            st["running_tasks"] = json!(engine.tasks().iter().filter(|t| t.status == "running").count());
            st["version"] = json!(env!("CARGO_PKG_VERSION"));
            Ok(st)
        }
        "system.reindex" => {
            ctx.require_admin()?;
            let sp2 = sp.clone();
            if flag(a, "wait", true) {
                Ok(json!({"reindexed": sp.reindex_all()?}))
            } else {
                Ok(json!({"status": "accepted", "task_id": engine.spawn_task("reindex", move || Ok(json!({"reindexed": sp2.reindex_all()?})))}))
            }
        }
        "compile" => {
            ctx.require_admin()?;
            let u = uri::normalize(s(a, "uri").unwrap_or("hippo://resources"))?;
            sp.check_for(ctx, &u)?;
            if flag(a, "wait", true) {
                sp.compile(&u)
            } else {
                sp.require(&u)?;
                let sp2 = sp.clone();
                Ok(json!({"status": "accepted", "task_id": engine.spawn_task("compile", move || sp2.compile(&u))}))
            }
        }

        // ── 文件系统 ──
        "fs.ls" => {
            let u = uri::normalize(s(a, "uri").unwrap_or("hippo://"))?;
            if !sp.can_see_for(ctx, &u) {
                return Err(Error::denied(format!("无权访问 {u}")));
            }
            let limit = num(a, "node_limit", 1000);
            let list: Vec<NodeInfo> = if flag(a, "recursive", false) { sp.walk(&u, None)?.into_iter().map(|x| x.0).collect() } else { sp.children(&u)? };
            let list: Vec<NodeInfo> = list.into_iter().filter(|n| sp.can_see_for(ctx, &n.uri)).take(limit).collect();
            if flag(a, "simple", false) {
                return Ok(json!(list.iter().map(|n| n.uri.clone()).collect::<Vec<_>>()));
            }
            Ok(json!(list.iter().map(info_json).collect::<Vec<_>>()))
        }
        "fs.tree" => {
            let u = uri::normalize(s(a, "uri").unwrap_or("hippo://"))?;
            if !sp.can_see_for(ctx, &u) {
                return Err(Error::denied(format!("无权访问 {u}")));
            }
            let lvl = num(a, "level_limit", 3);
            let limit = num(a, "node_limit", 2000);
            let base = u.len() + usize::from(!uri::is_root(&u));
            let out: Vec<Value> = sp
                .walk(&u, Some(lvl))?
                .into_iter()
                .filter(|(n, _)| sp.can_see_for(ctx, &n.uri))
                .take(limit)
                .map(|(n, d)| {
                    let mut v = info_json(&n);
                    v["depth"] = json!(d);
                    v["rel_path"] = json!(n.uri[base.min(n.uri.len())..]);
                    v
                })
                .collect();
            Ok(json!(out))
        }
        "fs.stat" => {
            let u = uri_arg(&sp, ctx, a, "uri").or_else(|e| if sp.can_see_for(ctx, req(a, "uri").unwrap_or("")) { uri::normalize(req(a, "uri")?) } else { Err(e) })?;
            Ok(info_json(&sp.info(&u)?))
        }
        "fs.mkdir" => {
            let u = uri_arg(&sp, ctx, a, "uri")?;
            sp.mkdir(&u)?;
            Ok(json!({"uri": u}))
        }
        "fs.rm" => {
            let u = uri_arg(&sp, ctx, a, "uri")?;
            let n = sp.remove(&u, flag(a, "recursive", false))?;
            Ok(json!({"uri": u, "removed": n}))
        }
        "fs.mv" => {
            let f = uri_arg(&sp, ctx, a, "from_uri")?;
            let t = uri_arg(&sp, ctx, a, "to_uri")?;
            sp.rename(&f, &t)?;
            Ok(json!({"from": f, "to": t}))
        }

        // ── 内容 ──
        "content.read" => {
            let u = uri_arg(&sp, ctx, a, "uri")?;
            let node = match sp.get(&u)? {
                Some(n) => n,
                None => {
                    // 兼容 .abstract.md / .overview.md 别名
                    let name = uri::name(&u);
                    let dir = uri::parent(&u).unwrap_or_default();
                    return match (name.as_str(), sp.get(&dir)?) {
                        (".abstract.md", Some(d)) => Ok(json!(d.abstract_)),
                        (".overview.md", Some(d)) => Ok(json!(d.overview)),
                        _ => Err(Error::not_found(format!("不存在: {u}"))),
                    };
                }
            };
            if node.is_dir {
                return Err(Error::invalid(format!("{u} 是目录，用 ls / abstract / overview")));
            }
            let off = num(a, "offset", 0);
            let lim = a.get("limit").and_then(|v| v.as_i64()).filter(|v| *v >= 0).map(|v| v as usize);
            let t: String = match lim {
                Some(l) => node.content.chars().skip(off).take(l).collect(),
                None => node.content.chars().skip(off).collect(),
            };
            Ok(json!(t))
        }
        "content.abstract" => Ok(json!(sp.require(&uri_arg(&sp, ctx, a, "uri")?)?.abstract_)),
        "content.overview" => {
            let n = sp.require(&uri_arg(&sp, ctx, a, "uri")?)?;
            Ok(json!(if n.overview.is_empty() { n.abstract_ } else { n.overview }))
        }
        "content.write" => {
            let u = uri_arg(&sp, ctx, a, "uri")?;
            let content = a.get("content").and_then(|v| v.as_str()).ok_or_else(|| Error::invalid("缺少参数 content"))?;
            if s(a, "mode") == Some("append") {
                sp.append_file(&u, content, &WriteOpts::default())?;
                sp.refresh_dirs(&[uri::parent(&u).unwrap()])?;
            } else {
                sp.write_and_refresh(&u, content, &WriteOpts::default())?;
            }
            Ok(json!({"uri": u, "size": content.len()}))
        }

        // ── 检索 ──
        "search.find" | "search.search" => {
            let target = match s(a, "target_uri") {
                Some(t) => {
                    let t = uri::normalize(t)?;
                    sp.check_for(ctx, &t)?;
                    Some(t)
                }
                None => None,
            };
            let r = FindReq {
                query: req(a, "query")?.to_string(),
                target_uri: target,
                limit: num(a, "limit", 10),
                score_threshold: a.get("score_threshold").and_then(|v| v.as_f64()).map(|v| v as f32),
                roots: ctx.search_roots(),
                context_type: s(a, "context_type").map(|s| s.to_string()),
                include_dirs: flag(a, "include_dirs", false),
            };
            let res = if op == "search.find" {
                sp.find(&r)?
            } else {
                let sctx = match s(a, "session_id") {
                    Some(id) => {
                        check_session(&sp, ctx, id)?;
                        sp.session_context(id, 6)
                    }
                    None => vec![],
                };
                sp.search(&r, &sctx)?
            };
            Ok(serde_json::to_value(res)?)
        }
        "search.grep" => {
            let u = uri::normalize(s(a, "uri").unwrap_or("hippo://resources"))?;
            sp.check_for(ctx, &u)?;
            let hits = sp.grep(&u, req(a, "pattern")?, flag(a, "case_insensitive", false), num(a, "node_limit", 200))?;
            Ok(json!(hits.into_iter().filter(|h| h["uri"].as_str().is_none_or(|x| sp.can_see_for(ctx, x))).collect::<Vec<_>>()))
        }
        "search.glob" => {
            let u = uri::normalize(s(a, "uri").unwrap_or("hippo://"))?;
            if !sp.can_see_for(ctx, &u) {
                return Err(Error::denied(format!("无权访问 {u}")));
            }
            let v = sp.glob(&u, req(a, "pattern")?, num(a, "node_limit", 1000))?;
            Ok(json!(v.iter().filter(|n| sp.can_see_for(ctx, &n.uri)).map(|n| n.uri.clone()).collect::<Vec<_>>()))
        }

        // ── 资源 / 技能 ──
        "resources.add" => {
            let parent = s(a, "parent").unwrap_or("hippo://resources").to_string();
            sp.check_for(ctx, &uri::normalize(&parent)?)?;
            if let Some(t) = s(a, "to") {
                sp.check_for(ctx, &uri::normalize(t)?)?;
            }
            let reason = s(a, "reason").unwrap_or("").to_string();
            let files: Option<Vec<(String, String)>> = a.get("files").and_then(|f| f.as_array()).map(|arr| {
                arr.iter().filter_map(|x| Some((x["rel"].as_str()?.to_string(), x["content"].as_str()?.to_string()))).collect()
            });
            let ar = AddResource {
                path: s(a, "path").map(|s| s.to_string()),
                text: s(a, "text").map(|s| s.to_string()),
                name: s(a, "name").map(|s| s.to_string()),
                to: s(a, "to").map(|s| s.to_string()),
                parent: Some(parent.clone()),
                reason: reason.clone(),
            };
            let name = s(a, "name").unwrap_or("upload").to_string();
            let sp2 = sp.clone();
            let work = move || match files {
                Some(f) => sp2.add_files(&parent, &name, &f, &reason),
                None => sp2.add_resource(&ar),
            };
            if flag(a, "wait", true) {
                work()
            } else {
                Ok(json!({"status": "accepted", "task_id": engine.spawn_task("add_resource", work)}))
            }
        }
        "skills.add" => sp.add_skill(&ctx.agent, req(a, "data")?),

        // ── 关联 ──
        "relations.link" => {
            let f = uri_arg(&sp, ctx, a, "from_uri")?;
            let tos: Vec<String> = match a.get("to_uris") {
                Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str()).map(uri::normalize).collect::<Result<_>>()?,
                Some(Value::String(x)) => vec![uri::normalize(x)?],
                _ => return Err(Error::invalid("缺少参数 to_uris")),
            };
            for t in &tos {
                sp.check_for(ctx, t)?;
            }
            sp.link(&f, &tos, s(a, "reason").unwrap_or(""))?;
            Ok(json!({"from": f, "to": tos}))
        }
        "relations.unlink" => {
            let f = uri_arg(&sp, ctx, a, "from_uri")?;
            let t = uri_arg(&sp, ctx, a, "to_uri")?;
            Ok(json!({"removed": sp.unlink(&f, &t)?}))
        }
        "relations.list" => Ok(json!(sp.relations(&uri_arg(&sp, ctx, a, "uri")?)?)),

        // ── 会话 ──
        "sessions.create" => sp.session_create(s(a, "session_id"), &ctx.user, &ctx.agent),
        "sessions.list" => {
            let all = sp.session_list()?;
            Ok(json!(all.into_iter().filter(|x| ctx.role != Role::User || x["user"] == ctx.user.as_str()).collect::<Vec<_>>()))
        }
        "sessions.get" => {
            let id = req(a, "session_id")?;
            check_session(&sp, ctx, id)?;
            sp.session_get(id)
        }
        "sessions.delete" => {
            let id = req(a, "session_id")?;
            check_session(&sp, ctx, id)?;
            sp.session_delete(id)?;
            Ok(json!({"deleted": id}))
        }
        "sessions.add_message" => {
            let id = req(a, "session_id")?;
            check_session(&sp, ctx, id)?;
            let parts: Vec<Value> = match (a.get("parts"), s(a, "content")) {
                (Some(Value::Array(p)), _) => p.clone(),
                (_, Some(c)) => vec![json!({"type": "text", "text": c})],
                _ => return Err(Error::invalid("需要 content 或 parts")),
            };
            sp.session_add(id, req(a, "role")?, parts)
        }
        "sessions.used" => {
            let id = req(a, "session_id")?;
            check_session(&sp, ctx, id)?;
            let cs: Vec<String> = a.get("contexts").and_then(|v| v.as_array()).map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            sp.session_used(id, &cs, s(a, "skill"))?;
            Ok(json!({"session_id": id}))
        }
        "sessions.commit" => {
            let id = req(a, "session_id")?;
            check_session(&sp, ctx, id)?;
            let owner = sp.session_owner(id)?;
            let c = sp.session_commit(id)?;
            let sp2 = sp.clone();
            let (agent, sid, msgs) = (ctx.agent.clone(), id.to_string(), c.messages);
            let work = move || {
                let cands = sp2.extract_memories(&msgs);
                let counts = sp2.store_memories(&owner, &agent, &cands, &format!("session/{sid}"))?;
                Ok(json!({"memories_extracted": counts, "candidates": cands.len()}))
            };
            let mut out = json!({"session_id": id, "archive_uri": c.archive_uri, "archived": c.archived});
            if flag(a, "wait", false) {
                let r = work()?;
                out["status"] = json!("committed");
                out["memories_extracted"] = r["memories_extracted"].clone();
            } else {
                out["status"] = json!("accepted");
                out["task_id"] = json!(engine.spawn_task("session_commit", work));
            }
            Ok(out)
        }
        // 直接对一段文本做记忆提取（调试 / GUI 预览），不写库
        "memories.preview" => {
            let msgs: Vec<Msg> = a.get("messages").and_then(|v| v.as_array()).map(|v| v.iter().map(|m| Msg { role: m["role"].as_str().unwrap_or("user").into(), text: m["content"].as_str().unwrap_or("").into() }).collect()).unwrap_or_default();
            let c = sp.extract_memories(&msgs);
            Ok(json!(c.iter().map(|x| json!({"category": x.category, "title": x.title, "content": x.content})).collect::<Vec<_>>()))
        }

        // ── 对话：先检索，再（有 VLM 时）让模型基于检索到的上下文回答 ──
        "chat.ask" => {
            let q = req(a, "query")?.to_string();
            let sid = s(a, "session_id").map(|x| x.to_string());
            let sctx = match &sid {
                Some(id) => {
                    check_session(&sp, ctx, id)?;
                    sp.session_context(id, 6)
                }
                None => vec![],
            };
            let r = FindReq { query: q.clone(), limit: num(a, "limit", 5), roots: ctx.search_roots(), ..Default::default() };
            let res = sp.search(&r, &sctx)?;
            let mut context = String::new();
            for h in res.hits().into_iter().take(5) {
                let body = sp.get(&h.uri)?.map(|n| n.content).unwrap_or_default();
                context.push_str(&format!("## {}\n{}\n\n", h.uri, crate::text::truncate_chars(&body, 1500)));
            }
            let answer = match engine.llm() {
                Some(llm) if !context.is_empty() => {
                    let sys = "你是基于上下文数据库回答问题的助手。只依据给定上下文作答，上下文不足就明说，并在回答末尾列出引用的 URI。";
                    Some(llm.chat(sys, &format!("上下文:\n{context}\n\n对话历史:\n{}\n\n问题: {q}", sctx.join("\n")))?)
                }
                _ => None,
            };
            if let Some(id) = &sid {
                sp.session_add(id, "user", vec![json!({"type": "text", "text": q})])?;
                if let Some(ans) = &answer {
                    sp.session_add(id, "assistant", vec![json!({"type": "text", "text": ans})])?;
                }
            }
            Ok(json!({"answer": answer, "contexts": serde_json::to_value(res)?}))
        }

        // ── 内置 Bot：能用工具查资料的 Agent（服务端需 --with-bot 才对外开放）──
        "bot.chat" => {
            let msg = req(a, "message")?;
            let sid = s(a, "session_id");
            if let Some(id) = sid {
                check_session(&sp, ctx, id)?;
            }
            crate::bot::run(engine, ctx, &sp, msg, sid, num(a, "max_steps", 4).clamp(1, 8))
        }

        // ── 打包 ──
        "pack.export" => {
            let u = uri_arg(&sp, ctx, a, "uri")?;
            sp.export_pack(&u, req(a, "to")?)
        }
        "pack.import" => {
            let parent = uri::normalize(s(a, "parent").unwrap_or("hippo://resources"))?;
            sp.check_for(ctx, &parent)?;
            sp.import_pack(req(a, "file_path")?, &parent, flag(a, "force", false))
        }
        _ => Err(Error::invalid(format!("未知操作: {op}"))),
    }
}

fn admin(engine: &Arc<Engine>, ctx: &Ctx, op: &str, a: &Value) -> Result<Value> {
    ctx.require_admin()?;
    // admin 只能管自己的 account；root 可指定
    let account = if ctx.role == Role::Root { s(a, "account").unwrap_or(&ctx.account).to_string() } else { ctx.account.clone() };
    match op {
        "admin.create_account" => {
            ctx.require_root()?;
            let r = engine.tenants.create_account(req(a, "account")?, req(a, "admin_user")?)?;
            engine.space(req(a, "account")?)?;
            Ok(r)
        }
        "admin.list_accounts" => {
            ctx.require_root()?;
            Ok(json!(engine.tenants.list_accounts()))
        }
        "admin.delete_account" => {
            ctx.require_root()?;
            let acc = req(a, "account")?;
            engine.tenants.delete_account(acc)?;
            engine.drop_account(acc)?;
            Ok(json!({"deleted": acc}))
        }
        "admin.register_user" => engine.tenants.register_user(&account, req(a, "user")?, s(a, "role").unwrap_or("user")),
        "admin.list_users" => Ok(json!(engine.tenants.list_users(&account)?)),
        "admin.remove_user" => {
            engine.tenants.remove_user(&account, req(a, "user")?)?;
            Ok(json!({"removed": req(a, "user")?}))
        }
        "admin.set_role" => {
            engine.tenants.set_role(&account, req(a, "user")?, req(a, "role")?)?;
            Ok(json!({"user": req(a, "user")?, "role": req(a, "role")?}))
        }
        "admin.regenerate_key" => engine.tenants.regenerate_key(&account, req(a, "user")?),
        _ => Err(Error::invalid(format!("未知操作: {op}"))),
    }
}
