//! Earlier versions of working-folder files: kept before every edit, delete
//! and restore, listed per file, restorable (by the user in Settings → Files,
//! or by the assistant after approval).
//!
//! Each version is a row in `workspace_versions` plus a copy named by its id in
//! `<data dir>/workspace-history/<user>/` (outside the folder, so the assistant
//! can't reach the copies with the file tools). The newest
//! [`HISTORY_KEEP`](super::HISTORY_KEEP) per user are kept.

use std::path::Path;

use futures::FutureExt;
use futures::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use torg_providers::ToolSpec;
use uuid::Uuid;

use super::{
    HISTORY_KEEP, diff, relative_display, resolve_existing, resolve_new, str_arg, write_atomic,
};
use crate::auth::UserCtx;
use crate::db::{ms_to_dt, now_ms};
use crate::files::human_size;
use crate::tools::{Tool, ToolCx};
use crate::{Core, Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct Version {
    pub id: Uuid,
    /// Where the file was (relative to the working folder).
    pub path: String,
    /// What replaced it: "edit", "delete" or "restore".
    pub reason: String,
    pub size: u64,
    pub created_at: jiff::Timestamp,
    /// A file exists at `path` now (restoring replaces it, keeping it as a version).
    pub exists_now: bool,
}

impl Core {
    /// Keep the current content of `p` (a file inside `root`) as a version.
    pub(super) async fn keep_version(
        &self,
        user: Uuid,
        root: &Path,
        p: &Path,
        reason: &'static str,
    ) -> Result<()> {
        let dir = self.history_dir(user);
        let rel = relative_display(root, p);
        let id = Uuid::now_v7();
        let src = p.to_path_buf();
        let dest = dir.join(id.to_string());
        let size = tokio::task::spawn_blocking(move || -> std::io::Result<u64> {
            std::fs::create_dir_all(&dir)?;
            std::fs::copy(&src, &dest)
        })
        .await
        .map_err(|e| Error::Internal(e.into()))?
        .map_err(|e| Error::Internal(anyhow::anyhow!("keeping the earlier version: {e}")))?;
        let uid = user.to_string();
        let dropped: Vec<String> = self
            .db()
            .write(move |c| {
                c.execute(
                    "INSERT INTO workspace_versions (id, user_id, path, reason, size, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id.to_string(), uid, rel, reason, size as i64, now_ms()],
                )?;
                let mut st = c.prepare(
                    "SELECT id FROM workspace_versions WHERE user_id = ?1
                     ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?2",
                )?;
                let old: Vec<String> = st
                    .query_map(params![uid, HISTORY_KEEP as i64], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                for o in &old {
                    c.execute("DELETE FROM workspace_versions WHERE id = ?1", [o])?;
                }
                Ok(old)
            })
            .await?;
        let dir = self.history_dir(user);
        for d in dropped {
            let _ = std::fs::remove_file(dir.join(d));
        }
        Ok(())
    }

    /// Refuse history access if the user has a custom host folder configured
    /// that is no longer permitted (e.g. demoted admin or `--allow-folders` off).
    async fn ensure_versions_allowed(&self, ctx: &UserCtx) -> Result<()> {
        if let Some((_, Some(_))) = self.workspace_row(ctx.user_id()).await?
            && !self.custom_allowed(ctx)
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    /// Versions, newest first: of one path, or of everything.
    pub async fn workspace_versions(
        &self,
        ctx: &UserCtx,
        path: Option<&str>,
    ) -> Result<Vec<Version>> {
        self.ensure_versions_allowed(ctx).await?;
        let root = self.workspace_root(ctx).await?;
        let path = match path.map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => Some(
                super::clean_relative(p)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            ),
            None => None,
        };
        let uid = ctx.user_id().to_string();
        let rows: Vec<(String, String, String, i64, i64)> = self
            .db()
            .read(move |c| {
                let mut st = c.prepare(
                    "SELECT id, path, reason, size, created_at FROM workspace_versions
                     WHERE user_id = ?1 AND (?2 IS NULL OR path = ?2)
                     ORDER BY created_at DESC, id DESC LIMIT 200",
                )?;
                let rows = st
                    .query_map(params![uid, path], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, reason, size, at)| {
                Some(Version {
                    id: id.parse().ok()?,
                    exists_now: resolve_existing(&root, &path).is_ok_and(|p| p.is_file()),
                    path,
                    reason,
                    size: size as u64,
                    created_at: ms_to_dt(at),
                })
            })
            .collect())
    }

    async fn version_row(&self, ctx: &UserCtx, id: Uuid) -> Result<Version> {
        let uid = ctx.user_id().to_string();
        let row: Option<(String, String, i64, i64)> = self
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT path, reason, size, created_at FROM workspace_versions WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?)
            })
            .await?;
        let (path, reason, size, at) = row.ok_or(Error::NotFound)?;
        Ok(Version {
            id,
            path,
            reason,
            size: size as u64,
            created_at: ms_to_dt(at),
            exists_now: false,
        })
    }

    /// A version's content.
    pub async fn workspace_version_bytes(
        &self,
        ctx: &UserCtx,
        id: Uuid,
    ) -> Result<(Version, Vec<u8>)> {
        self.ensure_versions_allowed(ctx).await?;
        let v = self.version_row(ctx, id).await?;
        let data = tokio::fs::read(self.history_dir(ctx.user_id()).join(id.to_string()))
            .await
            .map_err(|_| Error::invalid("that version's copy is missing"))?;
        Ok((v, data))
    }

    /// What restoring would change: (path, current text or "", version text), for text files.
    async fn plan_restore(
        &self,
        ctx: &UserCtx,
        id: Uuid,
    ) -> Result<(String, Option<Vec<u8>>, Vec<u8>)> {
        let (v, data) = self.workspace_version_bytes(ctx, id).await?;
        let current = self
            .workspace_read_bytes(ctx, &v.path)
            .await
            .ok()
            .map(|(_, d)| d);
        Ok((v.path, current, data))
    }

    /// What restoring a version would do, in words (a diff for text files).
    pub async fn workspace_restore_summary(&self, ctx: &UserCtx, id: Uuid) -> Result<String> {
        self.ensure_versions_allowed(ctx).await?;
        let (path, current, old) = self.plan_restore(ctx, id).await?;
        let size = human_size(old.len() as u64);
        Ok(match (current, String::from_utf8(old)) {
            (None, _) => format!("Bring back deleted {path} ({size})"),
            (Some(cur), Ok(old_text)) => match String::from_utf8(cur) {
                Ok(cur_text) if cur_text == old_text => format!("{path} already has this content"),
                Ok(cur_text) => format!(
                    "Restore an earlier version of {path}:\n{}",
                    diff(&cur_text, &old_text, &path)
                ),
                Err(_) => format!("Restore an earlier version of {path} ({size})"),
            },
            (Some(_), Err(_)) => format!("Restore an earlier version of {path} ({size})"),
        })
    }

    /// Put a version back at its path. The file there now (if any) is kept as a version first.
    pub async fn workspace_restore(&self, ctx: &UserCtx, id: Uuid) -> Result<String> {
        self.ensure_versions_allowed(ctx).await?;
        let (v, data) = self.workspace_version_bytes(ctx, id).await?;
        let root = self.workspace_root(ctx).await?;
        let target = match resolve_existing(&root, &v.path) {
            Ok(p) if p.is_dir() => {
                return Err(Error::invalid(format!("{:?} is a folder now", v.path)));
            }
            Ok(p) => {
                if std::fs::read(&p).is_ok_and(|now| now == data) {
                    return Ok(format!("{} already has that content", v.path));
                }
                self.keep_version(ctx.user_id(), &root, &p, "restore")
                    .await?;
                p
            }
            Err(_) => resolve_new(&root, &v.path, false)?,
        };
        write_atomic(&target, &data)?;
        self.publish(
            ctx.user_id(),
            crate::reminders::ServerEvent::Changed { what: "workspace" },
        );
        Ok(relative_display(&root, &target))
    }
}

/// The assistant's history tools.
pub(super) enum VersionTool {
    History,
    Restore,
}

impl Tool for VersionTool {
    fn spec(&self) -> ToolSpec {
        match self {
            VersionTool::History => ToolSpec {
                name: "workspace_history".into(),
                description: "Earlier versions of working-folder files (kept automatically before every edit or delete), \
                              newest first. Give path for one file; leave it out to list recent versions of everything, \
                              including deleted files."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path inside the working folder" } },
                }),
            },
            VersionTool::Restore => ToolSpec {
                name: "workspace_restore".into(),
                description: "Put an earlier version (version_id from workspace_history) back at its path. \
                              The current file, if any, is kept as a version itself, so this can be undone."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "version_id": { "type": "string" } },
                    "required": ["version_id"],
                }),
            },
        }
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            match self {
                VersionTool::History => {
                    let path = args.get("path").and_then(Value::as_str);
                    let list = cx.core.workspace_versions(cx.user, path).await.map_err(|e| e.to_string())?;
                    let tz = cx.tz.clone();
                    let rows: Vec<Value> = list
                        .iter()
                        .take(50)
                        .map(|v| {
                            json!({
                                "version_id": v.id,
                                "path": v.path,
                                "saved": v.created_at.to_zoned_datetime(tz.clone()).strftime("%Y-%m-%d %H:%M").to_string(),
                                "before": v.reason,
                                "size": human_size(v.size),
                                "file_exists_now": v.exists_now,
                            })
                        })
                        .collect();
                    Ok(json!({ "versions": rows, "total": list.len() }))
                }
                VersionTool::Restore => {
                    let id = parse_id(&args)?;
                    let path = cx.core.workspace_restore(cx.user, id).await.map_err(|e| e.to_string())?;
                    Ok(json!({ "restored": path }))
                }
            }
        }
        .boxed()
    }

    fn describe<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let VersionTool::Restore = self else {
                return None;
            };
            let id = parse_id(args).ok()?;
            cx.core.workspace_restore_summary(cx.user, id).await.ok()
        }
        .boxed()
    }
}

fn parse_id(args: &Value) -> std::result::Result<Uuid, String> {
    str_arg(args, "version_id")?
        .trim()
        .parse()
        .map_err(|_| "version_id isn't valid".to_owned())
}
