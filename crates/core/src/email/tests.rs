//! Email tests against a fake SMTP server (plain TCP, AUTH PLAIN/LOGIN).

use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;
use crate::testutil::{self, login};
use crate::tools::ToolPref;
use crate::{AdminCtx, Role};

#[derive(Debug, Clone, Default)]
struct Received {
    from: String,
    rcpts: Vec<String>,
    data: String,
}

type Inbox = Arc<Mutex<Vec<Received>>>;

async fn say(w: &mut tokio::net::tcp::OwnedWriteHalf, s: &str) {
    w.write_all(format!("{s}\r\n").as_bytes()).await.unwrap();
}

/// Minimal SMTP server. Password "app-pass" is accepted; RCPT to
/// "bounce@example.com" is rejected (to test partial failures).
async fn smtp_server() -> (u16, Inbox) {
    let inbox: Inbox = Arc::default();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let ib = inbox.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else {
                return;
            };
            let ib = ib.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                let mut cur = Received::default();
                say(&mut w, "220 fake ESMTP").await;
                let mut awaiting_login: u8 = 0;
                let mut user = String::new();
                while let Ok(Some(line)) = lines.next_line().await {
                    let upper = line.to_ascii_uppercase();
                    if awaiting_login == 1 {
                        user = String::from_utf8(STANDARD.decode(line.trim()).unwrap_or_default())
                            .unwrap_or_default();
                        awaiting_login = 2;
                        say(&mut w, "334 UGFzc3dvcmQ6").await;
                        continue;
                    }
                    if awaiting_login == 2 {
                        let pass =
                            String::from_utf8(STANDARD.decode(line.trim()).unwrap_or_default())
                                .unwrap_or_default();
                        awaiting_login = 0;
                        let ok = pass == "app-pass" && user == "me@example.com";
                        say(&mut w, if ok { "235 ok" } else { "535 bad credentials" }).await;
                        continue;
                    }
                    if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                        w.write_all(b"250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 OK\r\n")
                            .await
                            .unwrap();
                    } else if upper.starts_with("AUTH PLAIN") {
                        let b = line.split_whitespace().nth(2).unwrap_or("");
                        let raw = STANDARD.decode(b).unwrap_or_default();
                        let parts: Vec<&[u8]> = raw.split(|c| *c == 0).collect();
                        let ok = parts.len() == 3
                            && parts[1] == b"me@example.com"
                            && parts[2] == b"app-pass";
                        say(&mut w, if ok { "235 ok" } else { "535 bad credentials" }).await;
                    } else if upper.starts_with("AUTH LOGIN") {
                        awaiting_login = 1;
                        say(&mut w, "334 VXNlcm5hbWU6").await;
                    } else if upper.starts_with("MAIL FROM") {
                        cur = Received {
                            from: line[10..].trim().to_owned(),
                            ..Default::default()
                        };
                        say(&mut w, "250 ok").await;
                    } else if upper.starts_with("RCPT TO") {
                        if line.contains("bounce@example.com") {
                            say(&mut w, "550 no such user").await;
                        } else {
                            cur.rcpts.push(line[8..].trim().to_owned());
                            say(&mut w, "250 ok").await;
                        }
                    } else if upper == "DATA" {
                        say(&mut w, "354 go").await;
                        let mut data = String::new();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            data.push_str(&l);
                            data.push('\n');
                        }
                        cur.data = data;
                        ib.lock().unwrap().push(cur.clone());
                        say(&mut w, "250 queued").await;
                    } else if upper == "QUIT" {
                        say(&mut w, "221 bye").await;
                        return;
                    } else {
                        say(&mut w, "250 ok").await;
                    }
                }
            });
        }
    });
    (port, inbox)
}

async fn setup() -> (testutil::TestCore, UserCtx, Inbox) {
    let core = testutil::core().await;
    // The fake server is on loopback.
    core.set_network_policy(
        &AdminCtx::local_operator(),
        crate::netpolicy::NetworkPolicy {
            allow_user_private_urls: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = login(&core, "alice", Role::User).await;
    let (port, inbox) = smtp_server().await;
    core.set_email_account(&alice, account(port, "app-pass"))
        .await
        .unwrap();
    (core, alice, inbox)
}

fn account(port: u16, password: &str) -> EmailAccountInput {
    EmailAccountInput {
        from_address: "me@example.com".into(),
        from_name: Some("Me Myself".into()),
        smtp_host: "localhost".into(),
        smtp_port: Some(port),
        security: "none".into(),
        username: None,
        password: Some(password.into()),
    }
}

fn batch(to: &[&str]) -> Value {
    json!({ "messages": to.iter().enumerate().map(|(i, t)| json!({
        "to": [t], "subject": format!("Volunteer shift {i}"), "body": format!("Hi! You're on shift {i} on Saturday.\nThanks!")
    })).collect::<Vec<_>>() })
}

#[tokio::test]
async fn account_setup_checks_the_password_and_the_network_policy() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let (port, _) = smtp_server().await;
    // Loopback is the server's own network: refused for regular users by default.
    let err = core
        .set_email_account(&alice, account(port, "app-pass"))
        .await
        .err()
        .unwrap();
    assert!(
        err.to_string().contains("private or local network"),
        "{err}"
    );
    core.set_network_policy(
        &AdminCtx::local_operator(),
        crate::netpolicy::NetworkPolicy {
            allow_user_private_urls: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let err = core
        .set_email_account(&alice, account(port, "wrong"))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("couldn't sign in"), "{err}");
    assert!(
        core.email_account(&alice).await.unwrap().is_none(),
        "not saved"
    );
    let a = core
        .set_email_account(&alice, account(port, "app-pass"))
        .await
        .unwrap();
    assert_eq!(
        (a.username.as_str(), a.has_password),
        ("me@example.com", true)
    );
    // Password kept when omitted.
    let mut again = account(port, "");
    again.password = None;
    again.from_name = Some("Me".into());
    assert!(
        core.set_email_account(&alice, again)
            .await
            .unwrap()
            .has_password
    );
}

#[tokio::test]
async fn tools_appear_only_with_an_account_and_sending_asks_first() {
    let core = testutil::core().await;
    let bob = login(&core, "bob", Role::User).await;
    let names = |t: Vec<crate::tools::ToolInfo>| {
        t.into_iter()
            .map(|t| (t.name, t.confirm))
            .collect::<Vec<_>>()
    };
    assert!(
        !names(core.list_tools(&bob).await.unwrap())
            .iter()
            .any(|(n, _)| n.starts_with("email_"))
    );
    let (core, alice, _) = setup().await;
    let tools = names(core.list_tools(&alice).await.unwrap());
    assert!(tools.contains(&("email_draft_batch".into(), false)));
    assert!(tools.contains(&("email_send_batch".into(), true)));
}

#[tokio::test]
async fn drafts_are_sent_once_exactly_as_previewed() {
    let (core, alice, inbox) = setup().await;
    let reg = core.tool_registry(&alice).await.unwrap();
    let tz = jiff::tz::TimeZone::UTC;
    let cx = ToolCx {
        core: &core,
        user: &alice,
        tz: &tz,
        vision: false,
    };
    let call = |name: &str, args: Value| torg_providers::ToolCall {
        id: "1".into(),
        name: name.into(),
        arguments: args.to_string(),
    };

    let (ok, out) = reg
        .run(
            &cx,
            &call(
                "email_draft_batch",
                batch(&["Ana <ana@example.com>", "ben@example.com"]),
            ),
        )
        .await;
    assert!(ok, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let id = v["draft_id"].as_str().unwrap().to_owned();
    assert!(
        v["preview"]
            .as_str()
            .unwrap()
            .contains("2 emails from me@example.com")
    );
    assert!(inbox.lock().unwrap().is_empty(), "drafting sends nothing");

    // The approval prompt describes the batch, not just an id.
    let send = call("email_send_batch", json!({ "draft_id": id }));
    let summary = reg.describe(&cx, &send).await.unwrap();
    assert!(
        summary.starts_with("Send 2 emails from me@example.com"),
        "{summary}"
    );
    assert!(
        summary.contains("To Ana <ana@example.com>: \"Volunteer shift 0\" — Hi! You're on shift 0"),
        "{summary}"
    );

    let (ok, out) = reg.run(&cx, &send).await;
    assert!(ok, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (v["status"].as_str(), v["sent"].as_u64()),
        (Some("sent"), Some(2))
    );
    {
        let got = inbox.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].from, "<me@example.com>");
        assert_eq!(got[0].rcpts, ["<ana@example.com>"]);
        assert!(
            got[0].data.contains("From: \"Me Myself\" <me@example.com>"),
            "{}",
            got[0].data
        );
        assert!(got[0].data.contains("Subject: Volunteer shift 0"));
        assert!(got[1].data.contains("shift 1 on Saturday"));
    }
    // Never twice.
    let (ok, out) = reg.run(&cx, &send).await;
    assert!(!ok && out.contains("already sent"), "{out}");
    assert_eq!(inbox.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn partial_failures_are_reported_per_message() {
    let (core, alice, inbox) = setup().await;
    let drafts = parse_batch(&batch(&[
        "ana@example.com",
        "bounce@example.com",
        "cy@example.com",
    ]))
    .unwrap();
    let (id, _) = core.draft_email_batch(&alice, drafts).await.unwrap();
    let b = core.send_email_batch(&alice, id).await.unwrap();
    assert_eq!(b.status, "partial");
    let r = b.results.unwrap();
    assert_eq!(
        r.iter().map(|r| r.ok).collect::<Vec<_>>(),
        [true, false, true]
    );
    assert!(
        r[1].error.as_deref().unwrap().contains("no such user"),
        "{:?}",
        r[1]
    );
    assert_eq!(inbox.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn batches_are_private_and_validated() {
    let (core, alice, _) = setup().await;
    let bob = login(&core, "bob", Role::User).await;
    let (id, _) = core
        .draft_email_batch(&alice, parse_batch(&batch(&["ana@example.com"])).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        core.send_email_batch(&bob, id).await,
        Err(Error::Invalid(_)) | Err(Error::NotFound)
    ));
    assert!(core.list_email_batches(&bob).await.unwrap().is_empty());
    assert!(matches!(
        core.discard_email_batch(&bob, id).await,
        Err(Error::NotFound)
    ));
    core.discard_email_batch(&alice, id).await.unwrap();
    assert!(
        core.send_email_batch(&alice, id)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("already discarded")
    );

    for (bad, why) in [
        (json!({ "messages": [] }), "empty"),
        (
            json!({ "messages": [{ "to": ["not an address"], "subject": "x", "body": "y" }] }),
            "not an email address",
        ),
        (
            json!({ "messages": [{ "to": ["a@b.co"], "subject": "line\nbreak", "body": "y" }] }),
            "one-line subject",
        ),
        (
            json!({ "messages": [{ "to": [], "subject": "x", "body": "y" }] }),
            "no recipient",
        ),
        (batch(&vec!["a@b.co"; MAX_MESSAGES + 1]), "at most"),
    ] {
        let e = parse_batch(&bad).err().unwrap();
        assert!(e.contains(why), "{e}");
    }
    // A comma-separated string works too.
    let d = parse_batch(
        &json!({ "messages": [{ "to": "a@b.co, c@d.co", "subject": "x", "body": "y" }] }),
    )
    .unwrap();
    assert_eq!(d[0].draft.to, ["a@b.co", "c@d.co"]);
    let _ = ToolPref::default();
}

#[tokio::test]
async fn delete_approvals_have_readable_summaries() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let n = core
        .create_note(
            &alice,
            crate::notes::NoteInput {
                title: Some("Old shopping list".into()),
                body: Some("x".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let reg = core.tool_registry(&alice).await.unwrap();
    let tz = jiff::tz::TimeZone::UTC;
    let cx = ToolCx {
        core: &core,
        user: &alice,
        tz: &tz,
        vision: false,
    };
    let call = torg_providers::ToolCall {
        id: "1".into(),
        name: "note_delete".into(),
        arguments: json!({ "note_id": n.id }).to_string(),
    };
    assert_eq!(
        reg.describe(&cx, &call).await.as_deref(),
        Some("Delete the note \"Old shopping list\"")
    );
}

#[test]
fn markdown_becomes_safe_html() {
    let h = render_html(
        "Hi **Ana**,\nsee [the plan](https://example.com) and [this](javascript:alert(1)).\n\n<img src=https://tracker.example/p.gif> ![logo](https://x.example/l.png)\n\n- one\n- two",
        &[],
    );
    assert!(h.contains("<strong>Ana</strong>,<br />"), "{h}");
    assert!(
        h.contains("<a href=\"https://example.com\">the plan</a>"),
        "{h}"
    );
    assert!(!h.contains("javascript:"), "unsafe link dropped: {h}");
    assert!(h.contains("this"), "its text kept");
    assert!(
        h.contains("&lt;img src=https://tracker.example/p.gif&gt;"),
        "raw HTML shown as text: {h}"
    );
    assert!(!h.contains("<img"), "no images: {h}");
    assert!(h.contains("<li>one</li>"));
}

/// The decoded body of the attachment called `name` in a raw message
/// (base64, quoted-printable or 7bit).
fn attachment(data: &str, name: &str) -> Option<Vec<u8>> {
    let at = data.find(&format!("filename=\"{name}\""))?;
    let part = &data[at..];
    let headers_end = part.find("\n\n")?;
    let encoding = part[..headers_end]
        .lines()
        .find_map(|l| l.strip_prefix("Content-Transfer-Encoding: "))?
        .trim();
    let body: Vec<&str> = part[headers_end + 2..]
        .lines()
        .take_while(|l| !l.starts_with("--"))
        .collect();
    match encoding {
        "base64" => STANDARD.decode(body.concat().trim()).ok(),
        "quoted-printable" => {
            let joined = body.join("\n").replace("=\n", "");
            let b = joined.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'=' && i + 2 < b.len() {
                    out.push(
                        u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).ok()?, 16).ok()?,
                    );
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            Some(out)
        }
        _ => Some(body.join("\n").trim_end().as_bytes().to_vec()),
    }
}

#[tokio::test]
async fn attachments_from_files_notes_events_and_text() {
    let (core, alice, inbox) = setup().await;
    let pdf: Vec<u8> = b"%PDF-1.4 fake report "
        .iter()
        .copied()
        .chain((0u8..=255).cycle().take(3000))
        .collect();
    let file = core
        .upload_file(&alice, "report.pdf", Some("application/pdf"), pdf.clone())
        .await
        .unwrap();
    let note = core
        .create_note(
            &alice,
            crate::notes::NoteInput {
                title: Some("Agenda".into()),
                body: Some("1. Budget\n2. Plans".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let event = core
        .create_event(
            &alice,
            crate::calendar::EventInput {
                summary: Some("Board meeting".into()),
                start: Some("2027-02-01T10:00".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let args = json!({ "messages": [{
        "to": ["ana@example.com"],
        "subject": "Papers for Monday",
        "body": "Hi Ana,\nHere's the **report** and the agenda.",
        "attachments": [
            { "file_id": file.id },
            { "note_id": note.id },
            { "event_id": event.id },
            { "filename": "budget.csv", "content": "item,cost\nchairs,120\n" }
        ]
    }]});
    let (id, preview) = core
        .draft_email_batch(&alice, parse_batch(&args).unwrap())
        .await
        .unwrap();
    assert!(
        preview.contains("Attached: report.pdf (3 KB), Agenda.md (28 bytes)"),
        "{preview}"
    );
    assert!(
        preview.contains("Board meeting.ics") && preview.contains("budget.csv"),
        "{preview}"
    );

    // The draft is a snapshot: later edits to the note don't change what's sent.
    core.update_note(
        &alice,
        note.id,
        crate::notes::NoteInput {
            body: Some("CHANGED".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let b = core.send_email_batch(&alice, id).await.unwrap();
    assert_eq!(b.status, "sent", "{:?}", b.results);
    let data = inbox.lock().unwrap()[0].data.clone();
    assert!(data.contains("multipart/mixed"), "{data}");
    assert!(data.contains("multipart/alternative"));
    assert!(data.contains("text/html"));
    let pdf_part = &data[data.find("filename=\"report.pdf\"").unwrap()..];
    assert!(
        pdf_part[..200].contains("Content-Transfer-Encoding: base64"),
        "binary files go as base64"
    );
    assert_eq!(
        attachment(&data, "report.pdf").unwrap(),
        pdf,
        "binary file intact"
    );
    let agenda = String::from_utf8(attachment(&data, "Agenda.md").unwrap()).unwrap();
    assert_eq!(agenda, "# Agenda\n\n1. Budget\n2. Plans");
    let ics = String::from_utf8(attachment(&data, "Board meeting.ics").unwrap()).unwrap();
    assert!(
        ics.contains("BEGIN:VEVENT") && ics.contains("SUMMARY:Board meeting"),
        "{ics}"
    );
    assert_eq!(
        String::from_utf8(attachment(&data, "budget.csv").unwrap()).unwrap(),
        "item,cost\nchairs,120\n"
    );
}

#[tokio::test]
async fn attachment_problems_are_caught_when_drafting() {
    let (core, alice, _) = setup().await;
    let bob = login(&core, "bob", Role::User).await;
    let bobs = core
        .upload_file(&bob, "secret.txt", None, b"bob's".to_vec())
        .await
        .unwrap();
    let msg = |att: Value| json!({ "messages": [{ "to": ["a@b.co"], "subject": "x", "body": "y", "attachments": [att] }] });
    // Someone else's file is "not found".
    let err = core
        .draft_email_batch(
            &alice,
            parse_batch(&msg(json!({ "file_id": bobs.id }))).unwrap(),
        )
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("file not found"), "{err}");
    assert!(
        parse_batch(&msg(json!({ "nope": 1 })))
            .err()
            .unwrap()
            .contains("needs file_id")
    );
    assert!(
        parse_batch(&msg(json!({ "file_id": "not-a-uuid" })))
            .err()
            .unwrap()
            .contains("not a valid id")
    );
    let big = "x".repeat(MAX_TEXT_ATTACHMENT + 1);
    assert!(
        parse_batch(&msg(json!({ "filename": "a.txt", "content": big })))
            .err()
            .unwrap()
            .contains("at most 1 MB")
    );
    // Plain format: text only, no HTML part.
    let (core2, alice2, inbox) = setup().await;
    let args = json!({ "messages": [{ "to": ["a@b.co"], "subject": "x", "body": "**not bold**", "format": "plain" }] });
    let (id, _) = core2
        .draft_email_batch(&alice2, parse_batch(&args).unwrap())
        .await
        .unwrap();
    core2.send_email_batch(&alice2, id).await.unwrap();
    let data = inbox.lock().unwrap()[0].data.clone();
    assert!(
        !data.contains("text/html") && data.contains("**not bold**"),
        "{data}"
    );
}

#[tokio::test]
async fn inline_cid_images_render_safely_and_reject_non_images() {
    let (core, alice, inbox) = setup().await;
    // Minimal 1x1 PNG bytes.
    let png: Vec<u8> = vec![
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 255, 255, 63, 0,
        5, 254, 2, 254, 167, 53, 129, 132, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let img = core
        .upload_file(&alice, "logo.png", Some("image/png"), png)
        .await
        .unwrap();
    let txt = core
        .upload_file(&alice, "notes.txt", Some("text/plain"), b"hello".to_vec())
        .await
        .unwrap();

    // Non-image cannot be marked inline.
    let bad = json!({
        "messages": [{
            "to": ["a@b.co"], "subject": "x", "body": "![x](cid:n)",
            "attachments": [{ "file_id": txt.id, "inline": true, "cid": "n" }]
        }]
    });
    let err = core
        .draft_email_batch(&alice, parse_batch(&bad).unwrap())
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("only image attachments"), "{err}");

    // Inline PNG emits multipart/related + cid:logo, while external image is still stripped.
    let good = json!({
        "messages": [{
            "to": ["a@b.co"], "subject": "With logo",
            "body": "Hello!\n\n![Company \"logo\"](cid:logo)\n![track](https://evil.example/p.png)",
            "attachments": [{ "file_id": img.id, "inline": true, "cid": "logo" }]
        }]
    });
    let (id, prev) = core
        .draft_email_batch(&alice, parse_batch(&good).unwrap())
        .await
        .unwrap();
    assert!(prev.contains("inline, cid: logo"), "{prev}");
    core.send_email_batch(&alice, id).await.unwrap();
    let data = inbox.lock().unwrap()[0].data.clone();
    assert!(data.contains("multipart/related"), "{data}");
    assert!(data.contains("Content-ID: <logo>"), "{data}");
    assert!(data.contains("Content-Disposition: inline"), "{data}");
    let html_part = data
        .split("Content-Type: text/html")
        .nth(1)
        .expect("html part");
    let html_part = html_part.split("Content-ID:").next().unwrap_or(html_part);
    assert!(
        html_part.contains("cid:logo")
            && html_part.contains("Company &quot;logo&quot;")
            && !html_part.contains("evil.example"),
        "{html_part}"
    );
}
