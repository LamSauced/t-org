# Files and the working folder

## Reading uploaded files

Attach files in chat with the paperclip. The assistant can read them
(`file_read`):

| Kind | Formats |
|---|---|
| Text | TXT, Markdown, CSV, JSON, code, iCalendar, HTML |
| Documents | PDF, Word (.docx), OpenDocument (.odt) |
| Spreadsheets | Excel (.xlsx, .xlsm, .xlsb, .xls), OpenDocument (.ods): every sheet, as rows |
| Slides | PowerPoint (.pptx, with speaker notes), OpenDocument (.odp): slide by slide |
| Scans and images | scanned PDFs, PNG, JPEG, WebP, GIF, BMP, TIFF: the text in them, by OCR |

Old binary .doc/.ppt aren't supported (save as .docx/.pptx or PDF). Long files
are read a page (20,000 characters) at a time. Uploads are listed under Settings → Files → Uploaded files (15 MB per file,
250 MB per user) and can also be attached to emails.

### OCR (scans and photos of text)

Text in images and scanned PDFs is read on this machine with the
[ocrs](https://github.com/robertknight/ocrs) engine (no external service). Its
two small models (~12 MB) download into the models directory the first time
they're needed, checked against pinned hashes. Scanned PDFs: up to 30 pages,
JPEG or Flate-compressed page images (fax-style CCITT/JBIG2 scans aren't
supported yet). OCR output is marked as such since it can contain errors.

### Images for models that can see

Mark a provider as **"The model can see images"** (Settings → Models, or
`provider add --vision`) for vision models (Gemma 3, Qwen2.5-VL, Llama 4,
GPT-4o…). Then:

- Images attached to the latest messages (up to 4) are sent to the model with
  them, scaled to at most 1568 px and re-encoded as JPEG (which also strips
  location and camera metadata).
- `view_image` lets the assistant look at an uploaded image or one in the
  working folder.

Without the setting, models get the text found in images (OCR) instead.

## The working folder

Settings → Files → Working folder → **On** gives the assistant a folder to keep
and edit files in: drafts, lists, reports, summaries.

- **Where**: by default a private folder t-org manages
  (`<data dir>/workspaces/<user id>`). Admins can instead choose any folder on
  the server machine, e.g. `~/Documents/t-org`, when the operator allows it:
  `t-org-server --allow-folders` (or `allow_folders = true`), or in the desktop app
  "Let the assistant work in a folder of my choice on this computer" (on by
  default there). The files are read and written as the server's user.
- **What the assistant can do**, only inside that folder:

  | Tool | Asks first by default |
  |---|---|
  | `workspace_list`, `workspace_read` (also PDF/DOCX/ODT) | no |
  | `workspace_create_file` (new files only, never overwrites), `workspace_save_upload` | no |
  | `workspace_edit_file` (whole new content, or exact find/replace edits) | **yes**, the approval shows a diff |
  | `workspace_move`, `workspace_delete` | **yes** |
  | `workspace_history` (earlier versions) | no |
  | `workspace_restore` | **yes**, with a diff (or "bring back deleted …") |

  Like every tool, these can be switched off or set to ask under Settings → Tools.
- **Confinement**: paths are relative to the folder. Absolute paths, `..` that
  would leave it, and links pointing outside it are refused, for reading and
  writing.
- **Earlier versions**: before a file is edited, deleted or restored over, its
  previous version is kept (the latest 200 per user, stored in
  `<data dir>/workspace-history/<user id>/`, outside your folder). Settings →
  Files → Earlier versions lists them (the clock button next to a file shows
  just that file's), with a preview of what restoring changes, **Restore** /
  **Bring back**, and download. Restoring keeps the current file as a version
  too, so it can be undone. You can also ask the assistant ("undo that change").
- **Memory**: documents in the folder (text, PDF, Office/OpenDocument files)
  are indexed into memory like notes, so memory search and recall find them.
  Up to 2,000 files, 8 levels deep; hidden files, links, images and files over
  20 MB are skipped; very long documents are indexed up to 100,000 characters.
  Changes are picked up within a minute (right away when made through t-org).
  Turning the folder off removes its files from memory.
- **Email**: files in the folder can be attached (`workspace_path`).
- Settings → Files lets you browse the folder, upload, download and delete.

Writes are atomic (a temporary file, then a rename). Text the assistant writes is
limited to 2 MB per file; files it reads, to 20 MB.
