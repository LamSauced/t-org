//! Images for models that can see (providers marked "vision").
//!
//! - Images attached to recent messages are sent along with them.
//! - The `view_image` tool shows the model an uploaded or working-folder
//!   image; for models that can't see, it returns the text in the image (OCR).
//!
//! Images are scaled down (longest side [`MAX_SIDE`]) and re-encoded as JPEG,
//! which also drops any metadata (location, camera) from the original.

use base64::Engine;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use torg_providers::{Message, Role, ToolSpec};
use uuid::Uuid;

use crate::auth::UserCtx;
use crate::tools::{Tool, ToolCx};
use crate::{Core, Error, Result};

/// Longest side sent to the model (most vision models downscale beyond this anyway).
const MAX_SIDE: u32 = 1568;
/// Recent user messages whose attached images are sent.
const RECENT_MESSAGES: usize = 3;
/// Images sent per model call at most (they're large in tokens).
const MAX_IMAGES: usize = 4;

/// The image as a `data:image/jpeg;base64,…` URL, scaled down.
pub(crate) fn data_url(data: &[u8]) -> std::result::Result<String, String> {
    let img = image::load_from_memory(data).map_err(|e| format!("couldn't open the image: {e}"))?;
    let img = if img.width().max(img.height()) > MAX_SIDE {
        img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&image::DynamicImage::ImageRgb8(img.into_rgb8()))
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(jpeg)
    ))
}

/// Ids of images attached to a message (the `[attached file …]` marker lines).
pub(crate) fn attached_image_ids(content: &str) -> Vec<Uuid> {
    content
        .lines()
        .filter(|l| l.starts_with("[attached file \"") && l.ends_with(']'))
        .filter(|l| {
            l.split_whitespace()
                .any(|w| w.starts_with("type=image/") && w != "type=image/svg+xml]")
        })
        .filter_map(|l| {
            let id = l
                .split_whitespace()
                .find_map(|w| w.strip_prefix("file_id="))?;
            id.parse().ok()
        })
        .collect()
}

impl Core {
    /// Add attached images to the latest user messages (newest first, up to [`MAX_IMAGES`]).
    pub(crate) async fn attach_recent_images(&self, ctx: &UserCtx, history: &mut [Message]) {
        let mut left = MAX_IMAGES;
        let users = history
            .iter_mut()
            .rev()
            .filter(|m| m.role == Role::User)
            .take(RECENT_MESSAGES);
        for m in users {
            for id in attached_image_ids(&m.content) {
                if left == 0 {
                    break;
                }
                let Ok((_, data)) = self.read_file(ctx, id).await else {
                    continue;
                };
                match tokio::task::spawn_blocking(move || data_url(&data)).await {
                    Ok(Ok(url)) => {
                        m.images.push(url);
                        left -= 1;
                    }
                    _ => tracing::debug!(%id, "attached image couldn't be prepared"),
                }
            }
            if !m.images.is_empty() {
                // Otherwise models tend to call view_image for what they already have.
                m.content.push_str(
                    "\n[The attached image(s) are included with this message; no need to view them again.]",
                );
            }
        }
    }

    /// An image named by `file_id` or `workspace_path`: (name, bytes).
    async fn image_from_args(
        &self,
        ctx: &UserCtx,
        args: &Value,
    ) -> std::result::Result<(String, Vec<u8>), String> {
        let (name, data) = if let Some(id) = args.get("file_id").and_then(Value::as_str) {
            let id: Uuid = id
                .trim()
                .parse()
                .map_err(|_| "file_id isn't valid".to_owned())?;
            let (f, data) = self
                .read_file(ctx, id)
                .await
                .map_err(|_| "file not found".to_owned())?;
            (f.filename, data)
        } else if let Some(p) = args.get("workspace_path").and_then(Value::as_str) {
            self.workspace_read_bytes(ctx, p)
                .await
                .map_err(|e| e.to_string())?
        } else {
            return Err("give file_id (an uploaded file) or workspace_path".into());
        };
        if !crate::textract::is_image(&name, crate::files::guess_type(&name)) {
            return Err(format!(
                "{name} isn't an image (use file_read or workspace_read)"
            ));
        }
        Ok((name, data))
    }

    /// The image a successful `view_image` call showed, for the next model call.
    pub(crate) async fn viewed_image(
        &self,
        ctx: &UserCtx,
        arguments: &str,
    ) -> Result<(String, String)> {
        let args: Value =
            serde_json::from_str(arguments).map_err(|e| Error::invalid(e.to_string()))?;
        let (name, data) = self
            .image_from_args(ctx, &args)
            .await
            .map_err(Error::invalid)?;
        let url = tokio::task::spawn_blocking(move || data_url(&data))
            .await
            .map_err(|e| Error::Internal(e.into()))?
            .map_err(Error::invalid)?;
        Ok((name, url))
    }
}

/// Look at an image.
pub(crate) struct ViewImage;

pub(crate) const VIEW_IMAGE: &str = "view_image";

impl Tool for ViewImage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: VIEW_IMAGE.into(),
            description: "Look at an image: one the user uploaded (file_id) or one in the working folder (workspace_path). \
                          You'll see the image itself if you can view images; otherwise you get the text found in it."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "file_id": { "type": "string" },
                    "workspace_path": { "type": "string" },
                },
            }),
        }
    }

    fn call<'a>(
        &'a self,
        cx: &'a ToolCx<'a>,
        args: Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        async move {
            let (name, data) = cx.core.image_from_args(cx.user, &args).await?;
            if cx.vision {
                // The agent adds the image to the conversation right after this result.
                return Ok(json!({ "image": name, "shown": "the image follows in the next message" }));
            }
            let ct = crate::files::guess_type(&name).to_owned();
            match cx.core.extract_with_ocr(&name, &ct, data).await {
                Ok(text) => Ok(json!({
                    "image": name,
                    "note": "this model can't view images; this is the text found in it",
                    "text": text,
                })),
                Err(e) => Ok(json!({
                    "image": name,
                    "note": format!("this model can't view images, and no text was found in it ({e})"),
                })),
            }
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_and_scaling() {
        let id = Uuid::now_v7();
        let other = Uuid::now_v7();
        let msg = format!(
            "what's this?\n[attached file \"IMG 1.png\" file_id={id} size=10 type=image/png]\n\
             [attached file \"notes.pdf\" file_id={other} size=10 type=application/pdf]\n\
             [attached file \"logo.svg\" file_id={other} size=10 type=image/svg+xml]"
        );
        assert_eq!(attached_image_ids(&msg), vec![id]);

        let big = image::RgbImage::from_pixel(4000, 1000, image::Rgb([200, 30, 30]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(big)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let url = data_url(&png).unwrap();
        let b64 = url.strip_prefix("data:image/jpeg;base64,").unwrap();
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        let back = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((back.width(), back.height()), (1568, 392));
        assert!(data_url(b"not an image").is_err());
    }
}

#[cfg(test)]
mod agent_tests {
    use crate::agent::tests::{answer, call_named, setup_with};

    /// A small red PNG.
    fn png() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(40, 30, image::Rgb([220, 20, 20]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn image_count(m: &torg_providers::Message) -> usize {
        m.images.len()
    }

    #[tokio::test]
    async fn attached_images_reach_vision_models_only() {
        for vision in [true, false] {
            let (core, p, alice, cid) = setup_with(vec![answer("A red square.")], vision).await;
            let f = core
                .upload_file(&alice, "square.png", Some("image/png"), png())
                .await
                .unwrap();
            let msg = format!(
                "what is this?\n[attached file \"square.png\" file_id={} size=10 type=image/png]",
                f.id
            );
            let turn = core.start_turn(&alice, cid, msg).await.unwrap();
            let mut rx = turn.events;
            while rx.recv().await.is_some() {}
            let req = p.requests.lock().unwrap()[0].clone();
            let user = req.messages.last().unwrap();
            assert_eq!(image_count(user), usize::from(vision), "vision={vision}");
            if vision {
                assert!(user.images[0].starts_with("data:image/jpeg;base64,"));
                assert!(req.tools.iter().any(|t| t.name == "view_image"));
            }
        }
    }

    #[tokio::test]
    async fn view_image_shows_the_image_or_its_text() {
        // Vision: the image follows the tool result as a user message.
        let args = |id: uuid::Uuid| format!(r#"{{"file_id":"{id}"}}"#);
        let (core, p, alice, cid) = setup_with(vec![], true).await;
        let f = core
            .upload_file(&alice, "square.png", Some("image/png"), png())
            .await
            .unwrap();
        p.push(call_named("view_image", &args(f.id)));
        p.push(answer("It's red."));
        let turn = core
            .start_turn(&alice, cid, "look at my upload".into())
            .await
            .unwrap();
        let mut rx = turn.events;
        while rx.recv().await.is_some() {}
        let reqs = p.requests.lock().unwrap().clone();
        let msgs = &reqs[1].messages;
        let n = msgs.len();
        assert_eq!(msgs[n - 2].role, torg_providers::Role::Tool);
        assert!(
            msgs[n - 2].content.contains("follows in the next message"),
            "{}",
            msgs[n - 2].content
        );
        assert_eq!(msgs[n - 1].role, torg_providers::Role::User);
        assert!(msgs[n - 1].content.contains("square.png"));
        assert_eq!(image_count(&msgs[n - 1]), 1);

        // No vision: no image message; the tool result carries the OCR attempt.
        let (core, p, alice, cid) = setup_with(vec![], false).await;
        let f = core
            .upload_file(&alice, "doc.txt", Some("text/plain"), b"hello".to_vec())
            .await
            .unwrap();
        p.push(call_named("view_image", &args(f.id)));
        p.push(answer("ok"));
        let turn = core.start_turn(&alice, cid, "look".into()).await.unwrap();
        let mut rx = turn.events;
        while rx.recv().await.is_some() {}
        let reqs = p.requests.lock().unwrap().clone();
        let last = reqs[1].messages.last().unwrap();
        assert_eq!(last.role, torg_providers::Role::Tool);
        assert!(last.content.contains("isn't an image"), "{}", last.content);
    }
}
