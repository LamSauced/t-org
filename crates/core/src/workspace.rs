//! Each user's working folder: where the assistant stores and edits files.
//!
//! - By default a private folder t-org manages (`<data dir>/workspaces/<user>`).
//! - Admins may point theirs at any directory on this machine when the
//!   operator started the server with `--allow-folders` (desktop installs).
//!
//! Every path the assistant uses is resolved inside the folder: absolute
//! paths, `..` that climbs out, and symlinks pointing elsewhere are refused.
//! Listing, reading and creating files run freely; editing, moving and
//! deleting ask first by default (with a diff), and the previous version of
//! anything changed is kept (see [`versions`]) and can be restored.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use torg_providers::ToolSpec;
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::now_ms;
use crate::files::human_size;
use crate::tools::{Tool, ToolCx, ToolDef, ToolSource};
use crate::{Core, Error, Result};

/// Largest file the assistant writes in one call.
const MAX_WRITE: usize = 2 * 1024 * 1024;
/// Largest file it reads (text is paged).
const MAX_READ: u64 = crate::textract::MAX_INPUT as u64;
const MAX_LIST: usize = 500;
/// Saved earlier versions per user (oldest dropped first).
const HISTORY_KEEP: usize = 200;

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceInfo {
    pub enabled: bool,
    /// "managed" (inside t-org's data) or "folder" (a directory on this machine).
    pub kind: &'static str,
    /// The folder on disk (shown to the user; never to the model).
    pub path: String,
    /// This user may choose a folder on this machine.
    pub custom_allowed: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceInput {
    pub enabled: bool,
    /// A directory on this machine (admins with `--allow-folders`); `None`/"" = managed.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// Path relative to the working folder, with `/` separators.
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<jiff::Timestamp>,
}

// ------------------------------------------------------------------ paths

/// A relative path made safe: no root, no prefix, no `..` above the folder.
pub(crate) fn clean_relative(rel: &str) -> Result<PathBuf> {
    let rel = rel.trim();
    let mut out = PathBuf::new();
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(Error::invalid(format!(
                        "{rel:?} points outside the working folder"
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(Error::invalid(format!(
                    "use a path inside the working folder (relative, like \"notes/todo.md\"), not {rel:?}"
                )));
            }
        }
    }
    Ok(out)
}

fn inside(root: &Path, p: &Path) -> Result<()> {
    let root = root
        .canonicalize()
        .map_err(|e| Error::invalid(format!("working folder: {e}")))?;
    if p.starts_with(&root) {
        Ok(())
    } else {
        Err(Error::invalid(
            "that path leads outside the working folder (through a link)",
        ))
    }
}

/// An existing file or directory inside the folder (links followed, then checked).
fn resolve_existing(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = root.join(clean_relative(rel)?);
    let canon = p
        .canonicalize()
        .map_err(|_| Error::invalid(format!("{rel:?} doesn't exist")))?;
    inside(root, &canon)?;
    Ok(canon)
}

/// A path for a new file: parents created inside the folder; the file itself
/// must not exist (unless `existing_ok`) and must not be a link.
fn resolve_new(root: &Path, rel: &str, existing_ok: bool) -> Result<PathBuf> {
    let clean = clean_relative(rel)?;
    let name = clean
        .file_name()
        .ok_or_else(|| Error::invalid("a file name is required"))?
        .to_owned();
    let parent_rel = clean.parent().unwrap_or(Path::new(""));
    // Check the deepest existing ancestor before creating anything under it.
    let mut ancestor = root.join(parent_rel);
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf());
    }
    inside(
        root,
        &ancestor
            .canonicalize()
            .map_err(|e| Error::invalid(e.to_string()))?,
    )?;
    let parent = root.join(parent_rel);
    std::fs::create_dir_all(&parent)
        .map_err(|e| Error::invalid(format!("couldn't create folders: {e}")))?;
    let parent = parent
        .canonicalize()
        .map_err(|e| Error::invalid(e.to_string()))?;
    inside(root, &parent)?;
    let target = parent.join(name);
    match std::fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(Error::invalid("refusing to write through a link"))
        }
        Ok(m) if m.is_dir() => Err(Error::invalid(format!("{rel:?} is a folder"))),
        Ok(_) if !existing_ok => Err(Error::invalid(format!(
            "{rel:?} already exists (edit it instead)"
        ))),
        _ => Ok(target),
    }
}

fn relative_display(root: &Path, p: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    p.strip_prefix(&root)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Write via a unique temporary file and rename (no half-written files or symlink collisions).
fn write_atomic(target: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = target.with_file_name(format!(".t-org-tmp-{}", Uuid::now_v7()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| Error::invalid(format!("couldn't write: {e}")))?;
    if let Err(e) = file.write_all(data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::invalid(format!("couldn't write: {e}")));
    }
    drop(file);
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::invalid(format!("couldn't write: {e}"))
    })
}

const MANAGED_QUOTA_BYTES: u64 = 500 * 1024 * 1024;

fn dir_size(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// A unified diff for approvals and replies (trimmed).
pub(crate) fn diff(old: &str, new: &str, name: &str) -> String {
    let d = similar::TextDiff::from_lines(old, new);
    let text = d
        .unified_diff()
        .context_radius(2)
        .header(name, name)
        .to_string();
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > 80 {
        format!(
            "{}\n… ({} more diff lines)",
            lines[..80].join("\n"),
            lines.len() - 80
        )
    } else {
        text
    }
}

// ------------------------------------------------------------------ core

impl Core {
    pub(crate) fn managed_root(&self, user: Uuid) -> PathBuf {
        self.data_dir().join("workspaces").join(user.to_string())
    }

    fn history_dir(&self, user: Uuid) -> PathBuf {
        self.data_dir()
            .join("workspace-history")
            .join(user.to_string())
    }

    async fn workspace_row(&self, user: Uuid) -> Result<Option<(bool, Option<String>)>> {
        self.db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT enabled, path FROM workspaces WHERE user_id = ?1",
                    [user.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?)
            })
            .await
    }

    fn custom_allowed(&self, ctx: &UserCtx) -> bool {
        ctx.is_admin() && self.config().allow_folders
    }

    pub async fn workspace(&self, ctx: &UserCtx) -> Result<WorkspaceInfo> {
        let row = self.workspace_row(ctx.user_id()).await?;
        let (enabled, path) = row.unwrap_or((false, None));
        // A custom folder only counts while it's still allowed.
        let custom = path.filter(|_| self.custom_allowed(ctx));
        Ok(WorkspaceInfo {
            enabled,
            kind: if custom.is_some() {
                "folder"
            } else {
                "managed"
            },
            path: custom.unwrap_or_else(|| self.managed_root(ctx.user_id()).display().to_string()),
            custom_allowed: self.custom_allowed(ctx),
        })
    }

    pub async fn set_workspace(
        &self,
        ctx: &UserCtx,
        input: WorkspaceInput,
    ) -> Result<WorkspaceInfo> {
        let path = match input
            .path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            None => None,
            Some(_) if !self.custom_allowed(ctx) => {
                return Err(Error::invalid(if ctx.is_admin() {
                    "choosing a folder on this machine is turned off; the operator must start the server with --allow-folders"
                } else {
                    "only admins can choose a folder on the server machine"
                }));
            }
            Some(p) => {
                let pb = PathBuf::from(p);
                if !pb.is_absolute() {
                    return Err(Error::invalid(
                        "give the folder's full path, e.g. /home/me/Documents/t-org",
                    ));
                }
                let canon = pb
                    .canonicalize()
                    .map_err(|e| Error::invalid(format!("{p}: {e}")))?;
                if !canon.is_dir() {
                    return Err(Error::invalid(format!("{p} is not a folder")));
                }
                if canon.parent().is_none() {
                    return Err(Error::invalid(
                        "the root of the file system can't be the working folder",
                    ));
                }
                Some(canon.display().to_string())
            }
        };
        if input.enabled && path.is_none() {
            std::fs::create_dir_all(self.managed_root(ctx.user_id())).map_err(|e| {
                Error::Internal(anyhow::anyhow!("creating the working folder: {e}"))
            })?;
        }
        let uid = ctx.user_id().to_string();
        let enabled = input.enabled;
        self.db()
            .write(move |c| {
                c.execute(
                    "INSERT INTO workspaces (user_id, enabled, path, updated_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (user_id) DO UPDATE SET enabled = ?2, path = ?3, updated_at = ?4",
                    params![uid, enabled, path, now_ms()],
                )?;
                Ok(())
            })
            .await?;
        self.workspace(ctx).await
    }

    /// The folder's root, if enabled.
    pub(crate) async fn workspace_root(&self, ctx: &UserCtx) -> Result<PathBuf> {
        let w = self.workspace(ctx).await?;
        if !w.enabled {
            return Err(Error::invalid(
                "the working folder is off (Settings → Files)",
            ));
        }
        let root = PathBuf::from(&w.path);
        if w.kind == "managed" {
            std::fs::create_dir_all(&root).map_err(|e| Error::Internal(e.into()))?;
        }
        if !root.is_dir() {
            return Err(Error::invalid(format!(
                "the working folder {} is missing",
                w.path
            )));
        }
        Ok(root)
    }

    pub async fn workspace_list(&self, ctx: &UserCtx, rel: &str) -> Result<Vec<Entry>> {
        let root = self.workspace_root(ctx).await?;
        let rel = rel.to_owned();
        tokio::task::spawn_blocking(move || {
            let dir = if clean_relative(&rel_or_dot(&rel))?.as_os_str().is_empty() {
                root.canonicalize()
                    .map_err(|e| Error::invalid(e.to_string()))?
            } else {
                resolve_existing(&root, &rel)?
            };
            if !dir.is_dir() {
                return Err(Error::invalid(format!("{rel:?} is not a folder")));
            }
            let mut out = Vec::new();
            for e in std::fs::read_dir(&dir)
                .map_err(|e| Error::invalid(e.to_string()))?
                .flatten()
                .take(MAX_LIST)
            {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.ends_with(".t-org-tmp") {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                out.push(Entry {
                    path: relative_display(&root, &e.path()),
                    name,
                    is_dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    modified: meta
                        .modified()
                        .ok()
                        .and_then(|t| jiff::Timestamp::try_from(t).ok()),
                });
            }
            out.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            Ok(out)
        })
        .await
        .map_err(|e| Error::Internal(e.into()))?
    }

    /// A file's bytes (for reading, downloading, attaching).
    pub async fn workspace_read_bytes(
        &self,
        ctx: &UserCtx,
        rel: &str,
    ) -> Result<(String, Vec<u8>)> {
        let root = self.workspace_root(ctx).await?;
        let rel = rel.to_owned();
        tokio::task::spawn_blocking(move || {
            let p = resolve_existing(&root, &rel)?;
            let meta = std::fs::metadata(&p).map_err(|e| Error::invalid(e.to_string()))?;
            if !meta.is_file() {
                return Err(Error::invalid(format!("{rel:?} is not a file")));
            }
            if meta.len() > MAX_READ {
                return Err(Error::invalid(format!(
                    "{rel:?} is larger than {} MB",
                    MAX_READ / (1024 * 1024)
                )));
            }
            let data = std::fs::read(&p).map_err(|e| Error::invalid(e.to_string()))?;
            Ok((relative_display(&root, &p), data))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))?
    }

    /// Create a new file (never overwrites).
    pub async fn workspace_create(
        &self,
        ctx: &UserCtx,
        rel: &str,
        data: Vec<u8>,
    ) -> Result<String> {
        if data.len() > MAX_WRITE.max(crate::files::MAX_FILE_BYTES) {
            return Err(Error::invalid("the file is too large"));
        }
        let root = self.workspace_root(ctx).await?;
        let managed = root == self.managed_root(ctx.user_id());
        let rel = rel.to_owned();
        let out = tokio::task::spawn_blocking(move || {
            if managed && dir_size(&root).saturating_add(data.len() as u64) > MANAGED_QUOTA_BYTES {
                return Err(Error::invalid(format!(
                    "your working folder would exceed {} MB; delete some files first",
                    MANAGED_QUOTA_BYTES / (1024 * 1024)
                )));
            }
            let target = resolve_new(&root, &rel, false)?;
            write_atomic(&target, &data)?;
            Ok(relative_display(&root, &target))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        self.memory_wake();
        self.publish(
            ctx.user_id(),
            crate::reminders::ServerEvent::Changed { what: "workspace" },
        );
        Ok(out)
    }

    /// The new content of an edit, without writing: `(path, old, new)`.
    pub(crate) async fn workspace_plan_edit(
        &self,
        ctx: &UserCtx,
        rel: &str,
        edit: &Edit,
    ) -> Result<(String, String, String)> {
        let (shown, data) = self.workspace_read_bytes(ctx, rel).await?;
        let old = String::from_utf8(data).map_err(|_| {
            Error::invalid(format!("{rel:?} is not a text file; it can't be edited"))
        })?;
        let new = match edit {
            Edit::Replace(content) => content.clone(),
            Edit::FindReplace(pairs) => {
                let mut s = old.clone();
                for (i, (find, replace)) in pairs.iter().enumerate() {
                    match s.matches(find.as_str()).count() {
                        1 => s = s.replacen(find.as_str(), replace, 1),
                        0 => {
                            return Err(Error::invalid(format!(
                                "edit {}: the text to find isn't in the file",
                                i + 1
                            )));
                        }
                        n => {
                            return Err(Error::invalid(format!(
                                "edit {}: the text to find appears {n} times; include more context so it's unique",
                                i + 1
                            )));
                        }
                    }
                }
                s
            }
        };
        if new.len() > MAX_WRITE {
            return Err(Error::invalid("the file would be larger than 2 MB"));
        }
        Ok((shown, old, new))
    }

    pub(crate) async fn workspace_edit(
        &self,
        ctx: &UserCtx,
        rel: &str,
        edit: &Edit,
    ) -> Result<String> {
        let (shown, old, new) = self.workspace_plan_edit(ctx, rel, edit).await?;
        if old == new {
            return Ok("no change".into());
        }
        let root = self.workspace_root(ctx).await?;
        let p = resolve_existing(&root, rel)?;
        self.keep_version(ctx.user_id(), &root, &p, "edit").await?;
        write_atomic(&p, new.as_bytes())?;
        self.memory_wake();
        self.publish(
            ctx.user_id(),
            crate::reminders::ServerEvent::Changed { what: "workspace" },
        );
        Ok(diff(&old, &new, &shown))
    }

    pub async fn workspace_delete(&self, ctx: &UserCtx, rel: &str) -> Result<()> {
        let root = self.workspace_root(ctx).await?;
        let p = resolve_existing(&root, rel)?;
        if p == root
            .canonicalize()
            .map_err(|e| Error::invalid(e.to_string()))?
        {
            return Err(Error::invalid("the working folder itself can't be deleted"));
        }
        if p.is_dir() {
            std::fs::remove_dir(&p)
                .map_err(|_| Error::invalid(format!("{rel:?} is a folder that isn't empty")))?;
            self.publish(
                ctx.user_id(),
                crate::reminders::ServerEvent::Changed { what: "workspace" },
            );
            Ok(())
        } else {
            self.keep_version(ctx.user_id(), &root, &p, "delete")
                .await?;
            std::fs::remove_file(&p).map_err(|e| Error::invalid(e.to_string()))?;
            self.memory_wake();
            self.publish(
                ctx.user_id(),
                crate::reminders::ServerEvent::Changed { what: "workspace" },
            );
            Ok(())
        }
    }

    pub async fn workspace_move(&self, ctx: &UserCtx, from: &str, to: &str) -> Result<String> {
        let root = self.workspace_root(ctx).await?;
        let src = resolve_existing(&root, from)?;
        if src
            == root
                .canonicalize()
                .map_err(|e| Error::invalid(e.to_string()))?
        {
            return Err(Error::invalid("the working folder itself can't be moved"));
        }
        let dst = resolve_new(&root, to, false)?;
        std::fs::rename(&src, &dst).map_err(|e| Error::invalid(format!("couldn't move: {e}")))?;
        self.memory_wake();
        self.publish(
            ctx.user_id(),
            crate::reminders::ServerEvent::Changed { what: "workspace" },
        );
        Ok(relative_display(&root, &dst))
    }

    /// Workspace tools, when the folder is on.
    pub(crate) async fn workspace_tool_defs(&self, ctx: &UserCtx) -> Result<Vec<ToolDef>> {
        if !self.workspace(ctx).await?.enabled {
            return Ok(Vec::new());
        }
        Ok(vec![
            ToolDef::new(Arc::new(WsTool::List), ToolSource::Builtin, false),
            ToolDef::new(Arc::new(WsTool::Read), ToolSource::Builtin, false),
            ToolDef::new(Arc::new(WsTool::Create), ToolSource::Builtin, false),
            ToolDef::new(Arc::new(WsTool::SaveUpload), ToolSource::Builtin, false),
            ToolDef::new(Arc::new(WsTool::Edit), ToolSource::Builtin, true),
            ToolDef::new(Arc::new(WsTool::Move), ToolSource::Builtin, true),
            ToolDef::new(Arc::new(WsTool::Delete), ToolSource::Builtin, true),
            ToolDef::new(
                Arc::new(versions::VersionTool::History),
                ToolSource::Builtin,
                false,
            ),
            ToolDef::new(
                Arc::new(versions::VersionTool::Restore),
                ToolSource::Builtin,
                true,
            ),
        ])
    }
}

fn rel_or_dot(rel: &str) -> String {
    if rel.trim().is_empty() {
        ".".into()
    } else {
        rel.to_owned()
    }
}

/// How to change a text file.
#[derive(Debug, Clone)]
pub(crate) enum Edit {
    /// New full content.
    Replace(String),
    /// Exact `find` → `replace` pairs; each `find` must occur exactly once.
    FindReplace(Vec<(String, String)>),
}

fn parse_edit(args: &Value) -> std::result::Result<Edit, String> {
    match (
        args.get("content").and_then(Value::as_str),
        args.get("edits").and_then(Value::as_array),
    ) {
        (Some(c), None) => Ok(Edit::Replace(c.to_owned())),
        (None, Some(list)) if !list.is_empty() => list
            .iter()
            .map(|e| {
                let find = e
                    .get("find")
                    .and_then(Value::as_str)
                    .filter(|f| !f.is_empty());
                let replace = e.get("replace").and_then(Value::as_str);
                match (find, replace) {
                    (Some(f), Some(r)) => Ok((f.to_owned(), r.to_owned())),
                    _ => Err("each edit needs non-empty find and a replace".to_owned()),
                }
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .map(Edit::FindReplace),
        _ => Err("give either content (the whole new file) or edits (find/replace pairs)".into()),
    }
}

// ------------------------------------------------------------------ tools

#[derive(Clone, Copy)]
enum WsTool {
    List,
    Read,
    Create,
    SaveUpload,
    Edit,
    Move,
    Delete,
}

fn str_arg<'a>(args: &'a Value, k: &str) -> std::result::Result<&'a str, String> {
    args.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{k} is required"))
}

impl Tool for WsTool {
    fn spec(&self) -> ToolSpec {
        let path = json!({ "type": "string", "description": "Path inside the working folder, e.g. \"notes/plan.md\"" });
        let (name, description, params, required): (&str, &str, Value, &[&str]) = match self {
            WsTool::List => (
                "workspace_list",
                "List files and folders in the user's working folder (or a subfolder).",
                json!({ "path": { "type": "string", "description": "Subfolder (default: the top)" } }),
                &[],
            ),
            WsTool::Read => (
                "workspace_read",
                "Read a file from the working folder: text, PDF (scans via OCR), DOCX, ODT, spreadsheets, slides, images (text via OCR). Long files come in pages (offset).",
                json!({ "path": path, "offset": { "type": "integer" } }),
                &["path"],
            ),
            WsTool::Create => (
                "workspace_create_file",
                "Create a new text file in the working folder (folders are created as needed). Fails if it exists; use workspace_edit_file to change files.",
                json!({ "path": path, "content": { "type": "string" } }),
                &["path", "content"],
            ),
            WsTool::SaveUpload => (
                "workspace_save_upload",
                "Copy a file the user uploaded in chat (file_id) into the working folder.",
                json!({ "file_id": { "type": "string" }, "path": path }),
                &["file_id", "path"],
            ),
            WsTool::Edit => (
                "workspace_edit_file",
                "Change a text file in the working folder: either content (the whole new file) or edits, a list of {find, replace} where each find is exact text that appears once. The previous version is kept.",
                json!({
                    "path": path,
                    "content": { "type": "string" },
                    "edits": { "type": "array", "items": { "type": "object", "properties": { "find": { "type": "string" }, "replace": { "type": "string" } }, "required": ["find", "replace"] } }
                }),
                &["path"],
            ),
            WsTool::Move => (
                "workspace_move",
                "Move or rename a file or folder in the working folder.",
                json!({ "from": path, "to": path }),
                &["from", "to"],
            ),
            WsTool::Delete => (
                "workspace_delete",
                "Delete a file (or an empty folder) in the working folder. The file's last version is kept.",
                json!({ "path": path }),
                &["path"],
            ),
        };
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters: json!({ "type": "object", "properties": params, "required": required, "additionalProperties": false }),
        }
    }

    fn describe<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let (core, u) = (cx.core, cx.user);
            match self {
                WsTool::Edit => {
                    let path = str_arg(args, "path").ok()?;
                    let edit = parse_edit(args).ok()?;
                    let (shown, old, new) = core.workspace_plan_edit(u, path, &edit).await.ok()?;
                    Some(format!("Change {shown}:\n{}", diff(&old, &new, &shown)))
                }
                WsTool::Delete => {
                    let path = str_arg(args, "path").ok()?;
                    let (shown, data) = core.workspace_read_bytes(u, path).await.ok()?;
                    Some(format!(
                        "Delete {shown} ({}); a copy is kept",
                        human_size(data.len() as u64)
                    ))
                }
                WsTool::Move => Some(format!(
                    "Move {} to {}",
                    str_arg(args, "from").ok()?,
                    str_arg(args, "to").ok()?
                )),
                _ => None,
            }
        }
        .boxed()
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let (core, u) = (cx.core, cx.user);
            let e = |e: Error| e.to_string();
            match self {
                WsTool::List => {
                    let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                    let entries = core.workspace_list(u, path).await.map_err(e)?;
                    Ok(json!({
                        "entries": entries.iter().map(|x| json!({
                            "path": x.path,
                            "type": if x.is_dir { "folder" } else { "file" },
                            "size": if x.is_dir { Value::Null } else { json!(human_size(x.size)) },
                        })).collect::<Vec<_>>()
                    }))
                }
                WsTool::Read => {
                    let path = str_arg(&args, "path")?;
                    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let (shown, data) = core.workspace_read_bytes(u, path).await.map_err(e)?;
                    let ct = crate::files::guess_type(&shown).to_owned();
                    crate::files::read_page(core, &shown, &ct, data, offset).await
                }
                WsTool::Create => {
                    let path = str_arg(&args, "path")?;
                    let content = str_arg(&args, "content")?;
                    if content.len() > MAX_WRITE {
                        return Err("content is larger than 2 MB".into());
                    }
                    let shown = core
                        .workspace_create(u, path, content.as_bytes().to_vec())
                        .await
                        .map_err(e)?;
                    Ok(json!({ "created": shown }))
                }
                WsTool::SaveUpload => {
                    let id = Uuid::parse_str(str_arg(&args, "file_id")?.trim())
                        .map_err(|_| "file_id is not valid")?;
                    let (_, data) = core
                        .read_file(u, id)
                        .await
                        .map_err(|_| "file not found".to_owned())?;
                    let shown = core
                        .workspace_create(u, str_arg(&args, "path")?, data)
                        .await
                        .map_err(e)?;
                    Ok(json!({ "saved": shown }))
                }
                WsTool::Edit => {
                    let path = str_arg(&args, "path")?;
                    let edit = parse_edit(&args)?;
                    let d = core.workspace_edit(u, path, &edit).await.map_err(e)?;
                    Ok(json!({ "changed": path, "diff": d }))
                }
                WsTool::Move => {
                    let to = core
                        .workspace_move(u, str_arg(&args, "from")?, str_arg(&args, "to")?)
                        .await
                        .map_err(e)?;
                    Ok(json!({ "moved_to": to }))
                }
                WsTool::Delete => {
                    let path = str_arg(&args, "path")?;
                    core.workspace_delete(u, path).await.map_err(e)?;
                    Ok(json!({ "deleted": path }))
                }
            }
        }
        .boxed()
    }
}

mod versions;
pub use versions::Version;

#[cfg(test)]
mod tests;
