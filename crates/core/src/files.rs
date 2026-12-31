//! Files users upload (from chat), kept per user, e.g. to attach to emails.

use futures::FutureExt;
use futures::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use torg_providers::ToolSpec;
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::db::{now_ms, uuid_at};
use crate::tools::{Tool, ToolCx};
use crate::{Core, Error, Result};

/// Largest single file.
pub const MAX_FILE_BYTES: usize = 15 * 1024 * 1024;
/// Total stored per user.
const QUOTA_BYTES: i64 = 250 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct StoredFile {
    pub id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    pub created_at: jiff::Timestamp,
}

const COLS: &str = "id, filename, content_type, size, created_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredFile> {
    Ok(StoredFile {
        id: uuid_at(r, 0)?,
        filename: r.get(1)?,
        content_type: r.get(2)?,
        size: r.get(3)?,
        created_at: jiff::Timestamp::from_millisecond(r.get(4)?).unwrap_or_default(),
    })
}

/// A safe file name: no paths or control characters, at most 150 characters.
pub(crate) fn clean_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>' | '|' | '*' | '?' | ':'))
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    if cleaned.is_empty() {
        return "file".into();
    }
    // Keep the extension when shortening.
    if cleaned.chars().count() <= 150 {
        return cleaned.to_owned();
    }
    let (stem, ext) = cleaned.rsplit_once('.').unwrap_or((cleaned, ""));
    let keep = 150 - ext.chars().count().min(20) - 1;
    format!(
        "{}.{}",
        stem.chars().take(keep).collect::<String>(),
        ext.chars().take(20).collect::<String>()
    )
}

/// A content type from the name, when the uploader didn't give a useful one.
pub(crate) fn guess_type(filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "ics" => "text/calendar",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        _ => "application/octet-stream",
    }
}

/// Accept a plain `type/subtype` (parameters dropped); otherwise guess.
fn clean_type(given: Option<&str>, filename: &str) -> String {
    let t = given
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ok = t.split_once('/').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && t.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/.+-".contains(&c))
    });
    if ok && t != "application/octet-stream" {
        t
    } else {
        guess_type(filename).to_owned()
    }
}

impl Core {
    pub async fn upload_file(
        &self,
        ctx: &UserCtx,
        filename: &str,
        content_type: Option<&str>,
        data: Vec<u8>,
    ) -> Result<StoredFile> {
        if data.is_empty() {
            return Err(Error::invalid("the file is empty"));
        }
        if data.len() > MAX_FILE_BYTES {
            return Err(Error::invalid(format!(
                "files can be at most {} MB",
                MAX_FILE_BYTES / (1024 * 1024)
            )));
        }
        let filename = clean_filename(filename);
        let content_type = clean_type(content_type, &filename);
        let sha: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let uid = ctx.user_id();
        let id = Uuid::now_v7();
        let size = data.len() as i64;
        let f = StoredFile {
            id,
            filename,
            content_type,
            size,
            created_at: jiff::Timestamp::now(),
        };
        let w = f.clone();
        self.db()
            .write(move |c| {
                let used: i64 = c.query_row(
                    "SELECT COALESCE(SUM(size), 0) FROM files WHERE user_id = ?1",
                    [uid.to_string()],
                    |r| r.get(0),
                )?;
                if used + size > QUOTA_BYTES {
                    return Err(Error::invalid(format!(
                        "your files would exceed {} MB; delete some under Settings → Files",
                        QUOTA_BYTES / (1024 * 1024)
                    )));
                }
                c.execute(
                    "INSERT INTO files (id, user_id, filename, content_type, size, sha256, data, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![w.id.to_string(), uid.to_string(), w.filename, w.content_type, w.size, sha, data, now_ms()],
                )?;
                Ok(())
            })
            .await?;
        self.memory_wake();
        Ok(f)
    }

    pub async fn list_files(&self, ctx: &UserCtx) -> Result<Vec<StoredFile>> {
        let uid = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                let mut st = c.prepare(&format!(
                    "SELECT {COLS} FROM files WHERE user_id = ?1 ORDER BY created_at DESC LIMIT 200"
                ))?;
                Ok(st.query_map([uid], row)?.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// A file's details and contents (the owner's only).
    pub async fn read_file(&self, ctx: &UserCtx, id: Uuid) -> Result<(StoredFile, Vec<u8>)> {
        let uid = ctx.user_id().to_string();
        self.db()
            .read(move |c| {
                Ok(c.query_row(
                    &format!("SELECT {COLS}, data FROM files WHERE id = ?1 AND user_id = ?2"),
                    params![id.to_string(), uid],
                    |r| Ok((row(r)?, r.get::<_, Vec<u8>>(5)?)),
                )
                .optional()?)
            })
            .await?
            .ok_or(Error::NotFound)
    }

    pub async fn delete_file(&self, ctx: &UserCtx, id: Uuid) -> Result<()> {
        let uid = ctx.user_id().to_string();
        let n = self
            .db()
            .write(move |c| {
                Ok(c.execute(
                    "DELETE FROM files WHERE id = ?1 AND user_id = ?2",
                    params![id.to_string(), uid],
                )?)
            })
            .await?;
        if n == 0 {
            Err(Error::NotFound)
        } else {
            self.memory_wake();
            Ok(())
        }
    }
}

pub(crate) fn human_size(n: u64) -> String {
    match n {
        n if n >= 1024 * 1024 => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
        n if n >= 1024 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{n} bytes"),
    }
}

/// Characters of text returned per read (the rest is paged with `offset`).
pub(crate) const READ_PAGE: usize = 20_000;

/// Text for the model from file bytes, a page at a time.
/// (OCR for images and scans.)
pub(crate) async fn read_page(
    core: &Core,
    name: &str,
    content_type: &str,
    data: Vec<u8>,
    offset: usize,
) -> std::result::Result<Value, String> {
    let text = core.extract_with_ocr(name, content_type, data).await?;
    let (chunk, total, more) = crate::textract::page(&text, offset, READ_PAGE);
    let mut v = json!({ "name": name, "text": chunk, "total_chars": total });
    if more {
        v["next_offset"] = json!(offset + chunk.chars().count());
        v["note"] = json!("More text follows: call again with offset = next_offset.");
    }
    Ok(v)
}

pub(crate) struct FileList;

impl Tool for FileList {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "file_list".into(),
            description: "List files the user uploaded in chat (newest first), with the file_id used by file_read and email attachments.".into(),
            parameters: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        }
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        _args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let files = cx
                .core
                .list_files(cx.user)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "files": files.iter().take(50).map(|f| json!({
                    "file_id": f.id,
                    "filename": f.filename,
                    "type": f.content_type,
                    "size": human_size(f.size as u64),
                    "uploaded": f.created_at.to_string(),
                })).collect::<Vec<_>>()
            }))
        }
        .boxed()
    }
}

pub(crate) struct FileRead;

impl Tool for FileRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "file_read".into(),
            description: "Read the text of a file the user uploaded: text and code, PDFs (scanned ones via OCR), Word (.docx), \
                          OpenDocument (.odt/.ods/.odp), spreadsheets (.xlsx/.xls), slides (.pptx) and images (their text via OCR). \
                          Long files come in pages; pass offset to continue."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "file_id": { "type": "string" },
                    "offset": { "type": "integer", "description": "Character offset to start from (default 0)" }
                },
                "required": ["file_id"],
                "additionalProperties": false
            }),
        }
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let id = args
                .get("file_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
                .ok_or("file_id is required")?;
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let (f, data) = cx
                .core
                .read_file(cx.user, id)
                .await
                .map_err(|_| "file not found".to_owned())?;
            read_page(cx.core, &f.filename, &f.content_type, data, offset).await
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use crate::testutil::{self, login};

    #[test]
    fn names_and_types_are_cleaned() {
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename("C:\\Users\\me\\report.pdf"), "report.pdf");
        assert_eq!(clean_filename("a\u{0}b\nc\"d.txt"), "abcd.txt");
        assert_eq!(clean_filename("..."), "file");
        let long = format!("{}.pdf", "x".repeat(300));
        let c = clean_filename(&long);
        assert!(c.ends_with(".pdf") && c.chars().count() <= 150, "{c}");
        assert_eq!(
            clean_type(Some("application/pdf; charset=binary"), "x.pdf"),
            "application/pdf"
        );
        assert_eq!(clean_type(Some("bogus"), "x.csv"), "text/csv");
        assert_eq!(clean_type(None, "x.unknown"), "application/octet-stream");
    }

    #[tokio::test]
    async fn files_are_private_and_limited() {
        let core = testutil::core().await;
        let alice = login(&core, "alice", Role::User).await;
        let bob = login(&core, "bob", Role::User).await;
        let f = core
            .upload_file(&alice, "report.pdf", None, b"%PDF-1.4 hello".to_vec())
            .await
            .unwrap();
        assert_eq!((f.content_type.as_str(), f.size), ("application/pdf", 14));
        assert_eq!(
            core.read_file(&alice, f.id).await.unwrap().1,
            b"%PDF-1.4 hello"
        );
        assert!(matches!(
            core.read_file(&bob, f.id).await,
            Err(Error::NotFound)
        ));
        assert!(core.list_files(&bob).await.unwrap().is_empty());
        assert!(matches!(
            core.delete_file(&bob, f.id).await,
            Err(Error::NotFound)
        ));
        assert!(
            core.upload_file(&alice, "big.bin", None, vec![0; MAX_FILE_BYTES + 1])
                .await
                .is_err()
        );
        assert!(
            core.upload_file(&alice, "empty.txt", None, vec![])
                .await
                .is_err()
        );
        core.delete_file(&alice, f.id).await.unwrap();
        assert!(core.list_files(&alice).await.unwrap().is_empty());
    }
}
