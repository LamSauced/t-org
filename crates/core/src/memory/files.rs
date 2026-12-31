//! Working-folder files in memory: the text of documents in each user's
//! working folder is indexed like notes, so search and recall find it.
//!
//! The folder is scanned on each indexer pass (cheap: names and modification
//! times); only new or changed files are read. Images and scans aren't
//! indexed (OCR is too slow to run on everything); hidden files, links and
//! very large files are skipped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use uuid::Uuid;

use super::index::{Chunk, chunk_text, drop_source, replace_source};
use crate::{Core, Result};

/// Files looked at per folder.
const MAX_FILES: usize = 2000;
const MAX_DEPTH: usize = 8;
/// Text indexed per file (the start of very long documents).
const MAX_TEXT_CHARS: usize = 100_000;
/// Files read per pass; the rest wait for the next one.
const PER_PASS: usize = 100;

/// Kinds of files worth indexing.
fn indexable(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ics"
            | "vcf"
            | "html"
            | "htm"
            | "xml"
            | "org"
            | "rst"
            | "tex"
            | "log"
            | "pdf"
            | "docx"
            | "odt"
            | "xlsx"
            | "xls"
            | "ods"
            | "pptx"
            | "odp"
    )
}

/// (path relative to root, modified ms, absolute path)
fn scan(root: &Path) -> Vec<(String, i64, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            if out.len() >= MAX_FILES {
                return out;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            // file_type() doesn't follow links: links are skipped.
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                if depth + 1 < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() && indexable(&name) {
                let Ok(meta) = e.metadata() else { continue };
                if meta.len() > crate::textract::MAX_INPUT as u64 {
                    continue;
                }
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, modified, path));
            }
        }
    }
    out
}

fn file_chunks(rel: &str, text: &str) -> Vec<Chunk> {
    let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
    let label = format!("File \"{rel}\"");
    chunk_text(&format!("File: {rel}"), &text)
        .into_iter()
        .map(|text| Chunk {
            title: label.clone(),
            text,
        })
        .collect()
}

/// Memory source id of a working-folder file (ids are unique across users).
pub(crate) fn source_id(user: Uuid, rel: &str) -> String {
    format!("{user}:{rel}")
}

/// Memory source id of an uploaded file.
pub(crate) fn upload_source_id(id: Uuid) -> String {
    format!("upload:{id}")
}

fn upload_chunks(filename: &str, text: &str) -> Vec<Chunk> {
    let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
    let label = format!("Upload \"{filename}\"");
    chunk_text(&format!("Upload: {filename}"), &text)
        .into_iter()
        .map(|text| Chunk {
            title: label.clone(),
            text,
        })
        .collect()
}

impl Core {
    /// Bring every user's indexed working-folder files in line with their folder.
    pub(crate) async fn memory_reconcile_files(&self) -> Result<usize> {
        let allow_folders = self.config().allow_folders;
        // Every user with files indexed or a folder switched on.
        let users: Vec<(String, Option<bool>, Option<String>, String)> = self
            .db()
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT u.id, w.enabled, w.path, u.role FROM users u
                     LEFT JOIN workspaces w ON w.user_id = u.id
                     WHERE w.enabled = 1 OR EXISTS (SELECT 1 FROM memory_sources s WHERE s.user_id = u.id AND s.kind = 'file')",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let mut changed = 0;
        for (uid, enabled, path, role) in users {
            let Ok(user) = uid.parse::<Uuid>() else {
                continue;
            };
            let root = if enabled == Some(true) {
                // Same rule as the file tools: a custom folder counts only while allowed.
                let custom = path.filter(|_| role == "admin" && allow_folders);
                Some(
                    custom
                        .map(PathBuf::from)
                        .unwrap_or_else(|| self.managed_root(user)),
                )
            } else {
                None
            };
            changed += self.reconcile_user_files(user, root).await?;
        }
        changed += self.reconcile_uploaded_files().await?;
        if changed >= PER_PASS {
            self.memory_wake();
        }
        Ok(changed)
    }

    async fn reconcile_uploaded_files(&self) -> Result<usize> {
        let rows: Vec<(String, String, String, String, i64, i64)> = self
            .db()
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT id, user_id, filename, content_type, size, created_at FROM files",
                )?;
                Ok(st
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        let indexed: HashMap<String, i64> = self
            .db()
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT source_id, version FROM memory_sources
                     WHERE kind = 'file' AND source_id LIKE 'upload:%'",
                )?;
                Ok(st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        let mut stale: std::collections::HashSet<String> = indexed.keys().cloned().collect();
        let mut changed = 0;
        for (id_str, uid, filename, content_type, size, created_at) in rows {
            if !indexable(&filename) || size < 0 || size > crate::textract::MAX_INPUT as i64 {
                continue;
            }
            let Ok(id) = id_str.parse::<Uuid>() else {
                continue;
            };
            let sid = upload_source_id(id);
            stale.remove(&sid);
            if indexed.get(&sid) == Some(&created_at) || changed >= PER_PASS {
                continue;
            }
            let id_q = id_str.clone();
            let data: Option<Vec<u8>> = self
                .db()
                .read(move |c| {
                    Ok(
                        c.query_row("SELECT data FROM files WHERE id = ?1", [&id_q], |r| {
                            r.get(0)
                        })
                        .ok(),
                    )
                })
                .await?;
            let Some(data) = data else { continue };
            let name_for_task = filename.clone();
            let ct_for_task = content_type.clone();
            let chunks = tokio::task::spawn_blocking(move || {
                crate::textract::extract_text(&name_for_task, &ct_for_task, &data).ok()
            })
            .await
            .ok()
            .flatten()
            .map(|t| upload_chunks(&filename, &t))
            .unwrap_or_default();
            self.db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    replace_source(&tx, &uid, "file", &sid, created_at, None, &chunks)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
            changed += 1;
        }
        if !stale.is_empty() {
            changed += stale.len();
            self.db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    for sid in &stale {
                        drop_source(&tx, "file", sid)?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        Ok(changed)
    }

    async fn reconcile_user_files(&self, user: Uuid, root: Option<PathBuf>) -> Result<usize> {
        let uid = user.to_string();
        let indexed: HashMap<String, i64> = self
            .db()
            .read({
                let uid = uid.clone();
                move |c| {
                    let mut st = c.prepare(
                        "SELECT source_id, version FROM memory_sources
                         WHERE user_id = ?1 AND kind = 'file' AND source_id NOT LIKE 'upload:%'",
                    )?;
                    let rows = st
                        .query_map([&uid], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(rows)
                }
            })
            .await?;
        let files = match root.filter(|r| r.is_dir()) {
            Some(r) => tokio::task::spawn_blocking(move || scan(&r))
                .await
                .map_err(|e| crate::Error::Internal(e.into()))?,
            None => Vec::new(),
        };
        let mut stale: std::collections::HashSet<String> = indexed.keys().cloned().collect();
        let mut changed = 0;
        for (rel, modified, abs) in files {
            let sid = source_id(user, &rel);
            stale.remove(&sid);
            if indexed.get(&sid) == Some(&modified) || changed >= PER_PASS {
                continue;
            }
            let name = rel.clone();
            let chunks = tokio::task::spawn_blocking(move || {
                let data = std::fs::read(&abs).ok()?;
                let ct = crate::files::guess_type(&name);
                crate::textract::extract_text(&name, ct, &data).ok()
            })
            .await
            .ok()
            .flatten()
            .map(|t| file_chunks(&rel, &t))
            .unwrap_or_default();
            let uid = uid.clone();
            self.db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    replace_source(&tx, &uid, "file", &sid, modified, None, &chunks)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
            changed += 1;
        }
        if !stale.is_empty() {
            changed += stale.len();
            self.db()
                .write(move |c| {
                    let tx = c.transaction()?;
                    for sid in &stale {
                        drop_source(&tx, "file", sid)?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        Ok(changed)
    }
}
