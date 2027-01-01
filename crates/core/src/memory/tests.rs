//! Memory tests: a deterministic fake embedding server for the logic, plus a
//! live check against a local embedding server when one is running.

use axum::routing::post;
use serde_json::{Value, json};

use super::*;
use crate::agent::AgentEvent;
use crate::calendar::EventInput;
use crate::chat::NewConversation;
use crate::notes::NoteInput;
use crate::testutil::{self, login};
use crate::{AdminCtx, Role};
use sha2::Digest;

const DIMS: usize = 64;

/// Bag-of-words vectors (hashed), with a few synonyms folded together, so
/// "teeth" finds "dentist" but unrelated words don't.
fn fake_vec(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; DIMS];
    for w in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
    {
        let w = match w {
            "teeth" | "dental" | "checkup" => "dentist",
            "shopping" | "buy" | "store" => "groceries",
            other => other,
        };
        let h = w
            .bytes()
            .fold(7u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        v[(h % DIMS as u64) as usize] += 1.0;
    }
    v
}

async fn fake_embedding_server() -> String {
    let app = axum::Router::new().route(
        "/v1/embeddings",
        post(|axum::Json(body): axum::Json<Value>| async move {
            let inputs: Vec<String> = serde_json::from_value(body["input"].clone()).unwrap();
            let data: Vec<Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, t)| json!({ "index": i, "embedding": fake_vec(t) }))
                .collect();
            axum::Json(json!({ "data": data }))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

async fn note(core: &Core, ctx: &UserCtx, title: &str, body: &str) -> uuid::Uuid {
    core.create_note(
        ctx,
        NoteInput {
            title: Some(title.into()),
            body: Some(body.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn index(core: &Core) {
    core.memory_reconcile().await.unwrap();
    core.memory_embed_pending().await.unwrap();
}

async fn use_model(core: &Core, url: &str, threshold: f32) {
    core.set_embedding_settings(
        &AdminCtx::local_operator(),
        EmbeddingInput {
            base_url: Some(url.into()),
            model: Some("fake".into()),
            recall_threshold: Some(threshold),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

use crate::auth::UserCtx;

#[tokio::test]
async fn keyword_search_without_a_model_and_per_user_isolation() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let bob = login(&core, "bob", Role::User).await;
    let id = note(&core, &alice, "Wifi", "home network password: tangerine-42").await;
    note(&core, &bob, "Bob's wifi", "password: hunter2").await;
    index(&core).await;

    let hits = core
        .memory_search(&alice, "tangerine password", 5, None)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(
        (hits[0].kind.as_str(), hits[0].source_id.clone()),
        ("note", id.to_string())
    );
    assert!(hits[0].similarity.is_none(), "no model: keywords only");
    // Bob never sees Alice's note, and vice versa.
    assert!(
        core.memory_search(&bob, "tangerine", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        core.memory_search(&alice, "hunter2", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
    // FTS syntax in queries is harmless.
    core.memory_search(&alice, "\"pass* OR NEAR(", 5, None)
        .await
        .unwrap();

    // Edits and deletes are picked up.
    core.update_note(
        &alice,
        id,
        NoteInput {
            body: Some("router code: mango-7".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    index(&core).await;
    assert!(
        core.memory_search(&alice, "tangerine", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        core.memory_search(&alice, "mango", 5, None)
            .await
            .unwrap()
            .len(),
        1
    );
    core.delete_note(&alice, id).await.unwrap();
    // Even before the indexer runs, deleted sources are never returned.
    assert!(
        core.memory_search(&alice, "mango", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
    index(&core).await;
    let n: i64 = core.db().read(|c| Ok(c.query_row("SELECT COUNT(*) FROM memory_chunks WHERE kind = 'note' AND title LIKE '%Wifi%' AND title NOT LIKE '%Bob%'", [], |r| r.get(0))?)).await.unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn search_by_meaning_and_model_changes() {
    let core = testutil::core().await;
    let url = fake_embedding_server().await;
    use_model(&core, &url, 0.3).await;
    let alice = login(&core, "alice", Role::User).await;
    core.create_event(
        &alice,
        EventInput {
            summary: Some("Dentist".into()),
            start: Some("2027-01-04T15:00".into()),
            location: Some("Main St".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    note(&core, &alice, "Groceries", "eggs, bread, oat milk").await;
    index(&core).await;
    let st = core
        .memory_status(&AdminCtx::local_operator())
        .await
        .unwrap();
    assert_eq!((st.pending, st.dims), (0, Some(DIMS)), "{st:?}");

    // "teeth" shares no keyword with the event; meaning finds it.
    let hits = core.memory_search(&alice, "teeth", 3, None).await.unwrap();
    assert_eq!(hits[0].title, "Event \"Dentist\"", "{hits:?}");
    assert!(hits[0].similarity.unwrap() > 0.15, "{hits:?}");
    assert!(
        hits[0].text.contains("2027-01-04T15:00"),
        "{}",
        hits[0].text
    );

    // A different model: everything is pending again until re-embedded.
    core.set_embedding_settings(
        &AdminCtx::local_operator(),
        EmbeddingInput {
            model: Some("fake-2".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let st = core
        .memory_status(&AdminCtx::local_operator())
        .await
        .unwrap();
    assert_eq!(st.pending, st.chunks);
    core.memory_embed_pending().await.unwrap();
    assert_eq!(
        core.memory_status(&AdminCtx::local_operator())
            .await
            .unwrap()
            .pending,
        0
    );

    // A model that doesn't answer is refused and the old one kept.
    let err = core
        .set_embedding_settings(
            &AdminCtx::local_operator(),
            EmbeddingInput {
                base_url: Some("http://127.0.0.1:1".into()),
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("embedding model"), "{err}");
    assert_eq!(
        core.embedding_settings(&AdminCtx::local_operator())
            .await
            .unwrap()
            .base_url
            .as_deref(),
        Some(format!("{url}/v1").as_str())
    );
}

#[tokio::test]
async fn replies_recall_relevant_items_unless_turned_off() {
    use crate::agent::tests::{answer, setup};
    let url = fake_embedding_server().await;
    let (core, p, alice, cid) = setup(vec![
        answer("You have the dentist on Monday."),
        answer("Hello!"),
    ])
    .await;
    use_model(&core, &url, 0.3).await;
    note(
        &core,
        &alice,
        "Dentist",
        "Main St Dental, Monday 3pm, bring insurance card",
    )
    .await;
    note(&core, &alice, "Groceries", "eggs bread milk").await;
    index(&core).await;

    let mut turn = core
        .start_turn(&alice, cid, "when is my teeth checkup?".into())
        .await
        .unwrap();
    while turn.events.recv().await.is_some() {}
    let sys = p.requests.lock().unwrap()[0].messages[0].content.clone();
    assert!(sys.contains("bring insurance card"), "{sys}");
    assert!(
        !sys.contains("eggs bread"),
        "unrelated note not recalled: {sys}"
    );
    let (_, msgs) = core.get_conversation(&alice, cid).await.unwrap();
    let recalled = &msgs[1].meta.as_ref().unwrap()["recalled"];
    assert_eq!(recalled[0]["title"], "Note \"Dentist\"", "{recalled}");

    // Off: nothing added.
    let mut s = core.get_chat_settings(&alice).await.unwrap();
    s.recall = false;
    core.set_chat_settings(&alice, s).await.unwrap();
    let mut turn = core
        .start_turn(&alice, cid, "teeth checkup again".into())
        .await
        .unwrap();
    while turn.events.recv().await.is_some() {}
    let sys = p.requests.lock().unwrap()[1].messages[0].content.clone();
    assert!(!sys.contains("insurance"), "{sys}");
    let _ = AgentEvent::Text {
        text: String::new(),
    };
}

#[tokio::test]
async fn chat_messages_are_indexed_but_not_recalled_into_their_own_conversation() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let conv = core
        .create_conversation(&alice, NewConversation::default())
        .await
        .unwrap();
    core.db()
        .write(move |c| {
            crate::chat::insert_message(
                c,
                conv.id,
                crate::chat::NewMessage::text(
                    torg_providers::Role::User,
                    "My sister's birthday is March 3rd and she loves orchids",
                ),
            )?;
            crate::chat::insert_message(
                c,
                conv.id,
                crate::chat::NewMessage::text(torg_providers::Role::User, "ok"),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    index(&core).await;
    let hits = core
        .memory_search(&alice, "orchids", 5, None)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "message");
    assert!(hits[0].text.contains("User ("), "{}", hits[0].text);
    assert!(
        core.memory_search(&alice, "orchids", 5, Some(conv.id))
            .await
            .unwrap()
            .is_empty()
    );
    // Deleting the conversation removes its messages from memory.
    core.delete_conversation(&alice, conv.id).await.unwrap();
    index(&core).await;
    let n: i64 = core
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM memory_chunks WHERE kind = 'message'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(n, 0);
}

/// Live: the local Qwen3-Embedding server (T_ORG_TEST_EMBED_URL, default :8081), if running.
#[tokio::test]
async fn live_embedding_server_finds_by_meaning() {
    let url =
        std::env::var("T_ORG_TEST_EMBED_URL").unwrap_or_else(|_| "http://127.0.0.1:8081".into());
    let core = testutil::core().await;
    let r = core
        .set_embedding_settings(
            &AdminCtx::local_operator(),
            EmbeddingInput {
                base_url: Some(url.clone()),
                query_prefix: Some("Instruct: Given a question from the user, retrieve their notes, calendar entries and past conversations that help answer it\nQuery: ".into()),
                ..Default::default()
            },
        )
        .await;
    if let Err(e) = r {
        eprintln!("SKIPPED (no embedding server at {url}): {e}");
        return;
    }
    let alice = login(&core, "alice", Role::User).await;
    note(&core, &alice, "Wifi", "home network password: tangerine-42").await;
    note(&core, &alice, "Groceries", "eggs, bread, oat milk").await;
    note(
        &core,
        &alice,
        "Passport",
        "renew before the trip to Japan in April",
    )
    .await;
    index(&core).await;
    let hits = core
        .memory_search(&alice, "what's the code for the internet at home?", 3, None)
        .await
        .unwrap();
    assert_eq!(hits[0].title, "Note \"Wifi\"", "{hits:?}");
    let hits = core
        .memory_search(&alice, "travel documents", 3, None)
        .await
        .unwrap();
    assert_eq!(hits[0].title, "Note \"Passport\"", "{hits:?}");
    eprintln!(
        "live similarities: {:?}",
        hits.iter()
            .map(|h| (h.title.clone(), h.similarity))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn many_tools_are_narrowed_to_relevant_ones() {
    let core = testutil::core().await;
    let url = fake_embedding_server().await;
    use_model(&core, &url, 0.3).await;
    let spec = |name: &str, desc: &str| torg_providers::ToolSpec {
        name: name.into(),
        description: desc.into(),
        parameters: json!({}),
    };
    let mut specs: Vec<(torg_providers::ToolSpec, bool)> =
        vec![(spec("note_delete", "Delete a note"), true)];
    for i in 0..30 {
        specs.push((
            spec(
                &format!("weather_{i}"),
                &format!("Weather forecast station {i}"),
            ),
            false,
        ));
    }
    specs.push((spec("book_dentist", "Book a dentist appointment"), false));
    specs.push((spec("used_before", "Something unrelated"), false));
    let q = core
        .memory_query_vec("I need a teeth checkup")
        .await
        .unwrap();
    let used = std::collections::HashSet::from(["used_before".to_owned()]);
    let chosen: Vec<String> = core
        .select_tools(specs.clone(), Some(&q), &used)
        .await
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(chosen.contains(&"book_dentist".into()), "{chosen:?}");
    assert!(
        chosen.contains(&"note_delete".into()),
        "built-ins always kept"
    );
    assert!(
        chosen.contains(&"used_before".into()),
        "tools used in the conversation kept"
    );
    assert!(chosen.len() <= 1 + 1 + 10, "{}", chosen.len());
    // Without a query vector (no model / embedding failed): everything.
    assert_eq!(
        core.select_tools(specs.clone(), None, &used).await.len(),
        specs.len()
    );
}

/// Built-in model, from files already on disk (T_ORG_TEST_GGUF / T_ORG_TEST_TOKENIZER,
/// defaulting to a local Qwen3-Embedding-0.6B Q8 GGUF), so tests never download 640 MB.
#[cfg(feature = "local-embed")]
#[tokio::test]
async fn builtin_model_from_local_files() {
    let gguf = std::env::var("T_ORG_TEST_GGUF").unwrap_or_else(|_| {
        format!(
            "{}/Downloads/Qwen3-Embedding-0.6B.Q8_0.gguf",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    let tok = std::env::var("T_ORG_TEST_TOKENIZER").unwrap_or_else(|_| {
        format!(
            "{}/../../target/test-models/Qwen3-Embedding-0.6B-tokenizer.json",
            env!("CARGO_MANIFEST_DIR")
        )
    });
    if !std::path::Path::new(&gguf).is_file() || !std::path::Path::new(&tok).is_file() {
        eprintln!("SKIPPED: no local model files ({gguf}, {tok})");
        return;
    }
    let core = testutil::core().await;
    let op = AdminCtx::local_operator();
    // Default mode, nothing downloaded: keyword search only, and the reason is reported.
    let s = core.embedding_settings(&op).await.unwrap();
    assert_eq!(
        (s.mode.as_str(), s.builtin_download.state),
        ("builtin", "missing")
    );
    assert!(
        s.query_prefix.starts_with("Instruct:"),
        "Qwen3 instruction is the built-in default"
    );
    let err = core.test_embedding(&op).await.err().unwrap();
    assert!(err.to_string().contains("isn't downloaded yet"), "{err}");

    let s = core
        .set_embedding_settings(
            &op,
            EmbeddingInput {
                gguf_path: Some(gguf),
                tokenizer_path: Some(tok),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(s.builtin_loaded, "{s:?}");
    assert_eq!(core.test_embedding(&op).await.unwrap(), 1024);

    let alice = login(&core, "alice", Role::User).await;
    note(&core, &alice, "Wifi", "home network password: tangerine-42").await;
    note(
        &core,
        &alice,
        "Passport",
        "renew before the trip to Japan in April",
    )
    .await;
    index(&core).await;
    let hits = core
        .memory_search(&alice, "travel documents", 2, None)
        .await
        .unwrap();
    assert_eq!(hits[0].title, "Note \"Passport\"", "{hits:?}");
    eprintln!(
        "built-in similarities: {:?}",
        hits.iter()
            .map(|h| (h.title.clone(), h.similarity))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn downloads_are_verified_before_use() {
    let app = axum::Router::new().route(
        "/model.bin",
        axum::routing::get(|| async { "not the model you were promised" }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let core = testutil::core().await;
    let url = format!("http://{addr}/model.bin");
    let body = "not the model you were promised";
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("model.bin");
    let wrong = builtin::FileSpec {
        file: "model.bin",
        url: &url,
        sha256: &"0".repeat(64),
        size: body.len() as u64,
    };
    let err = core.download_file(&wrong, &dest, 0).await.err().unwrap();
    assert!(err.to_string().contains("failed verification"), "{err}");
    assert!(
        !dest.exists() && !dest.with_extension("part").exists(),
        "nothing left behind"
    );
    let sha: String = sha2::Sha256::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let right = builtin::FileSpec {
        sha256: &sha,
        ..wrong
    };
    core.download_file(&right, &dest, 0).await.unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), body);
}

#[tokio::test]
async fn working_folder_files_are_indexed() {
    use crate::workspace::WorkspaceInput;
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let bob = login(&core, "bob", Role::User).await;
    let on = |enabled| WorkspaceInput {
        enabled,
        path: None,
    };
    let root = std::path::PathBuf::from(core.set_workspace(&alice, on(true)).await.unwrap().path);
    std::fs::create_dir_all(root.join("plans")).unwrap();
    std::fs::write(
        root.join("plans/trip.md"),
        "# Kyoto\nBook the ryokan near Gion by Friday.",
    )
    .unwrap();
    std::fs::write(
        root.join("report.pdf"),
        crate::textract::tests::minimal_pdf("Quarterly marmalade output rose"),
    )
    .unwrap();
    std::fs::write(root.join(".hidden.md"), "ryokan secret").unwrap();
    std::fs::write(root.join("photo.png"), [0x89, 0x50, 0x4e, 0x47]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(core.data_dir().join("t-org.db"), root.join("db-link.md")).unwrap();

    assert_eq!(
        core.memory_reconcile_files().await.unwrap(),
        2,
        "trip.md and report.pdf only"
    );
    let hits = core.memory_search(&alice, "ryokan", 5, None).await.unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(
        (hits[0].kind.as_str(), hits[0].title.as_str()),
        ("file", "File \"plans/trip.md\"")
    );
    assert!(hits[0].text.contains("Gion"));
    let hits = core
        .memory_search(&alice, "marmalade", 5, None)
        .await
        .unwrap();
    assert_eq!(hits[0].title, "File \"report.pdf\"");
    assert!(
        core.memory_search(&bob, "ryokan", 5, None)
            .await
            .unwrap()
            .is_empty(),
        "per user"
    );
    assert_eq!(
        core.memory_reconcile_files().await.unwrap(),
        0,
        "unchanged files aren't read again"
    );

    // Edits are picked up, deletions dropped.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let edit = crate::workspace::Edit::Replace("# Kyoto\nBooked the machiya instead.".into());
    core.workspace_edit(&alice, "plans/trip.md", &edit)
        .await
        .unwrap();
    std::fs::remove_file(root.join("report.pdf")).unwrap();
    assert_eq!(core.memory_reconcile_files().await.unwrap(), 2);
    assert!(
        core.memory_search(&alice, "ryokan", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        core.memory_search(&alice, "machiya", 5, None)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        core.memory_search(&alice, "marmalade", 5, None)
            .await
            .unwrap()
            .is_empty()
    );

    // Turning the folder off removes its files from memory.
    core.set_workspace(&alice, on(false)).await.unwrap();
    core.memory_reconcile_files().await.unwrap();
    assert!(
        core.memory_search(&alice, "machiya", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn uploaded_files_are_indexed_and_removed_on_delete() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let f = core
        .upload_file(
            &alice,
            "recipe.md",
            Some("text/markdown"),
            b"Secret ingredient: cardamom-pistachio glaze".to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(core.memory_reconcile_files().await.unwrap(), 1);
    let hits = core
        .memory_search(&alice, "cardamom", 5, None)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].kind, "file");
    assert!(hits[0].title.contains("recipe.md"), "{hits:?}");

    core.delete_file(&alice, f.id).await.unwrap();
    core.memory_reconcile_files().await.unwrap();
    assert!(
        core.memory_search(&alice, "cardamom", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn plan(core: &Core, ctx: &UserCtx) -> index::Plan {
    let user = ctx.user_id().to_string();
    core.db()
        .read(move |c| index::plan_user(c, &user))
        .await
        .unwrap()
}

#[tokio::test]
async fn only_changed_sources_are_reindexed() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let a = note(&core, &alice, "A", "first note").await;
    let b = note(&core, &alice, "B", "second note").await;
    assert_eq!(plan(&core, &alice).await.changed.len(), 2);
    index(&core).await;
    assert_eq!(plan(&core, &alice).await, index::Plan::default());
    assert_eq!(core.memory_reconcile().await.unwrap(), 0);

    // Versions are in milliseconds: make sure the edit gets a new one.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    core.update_note(
        &alice,
        a,
        NoteInput {
            body: Some("edited".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    core.delete_note(&alice, b).await.unwrap();
    let p = plan(&core, &alice).await;
    assert_eq!(p.changed, [("note", a.to_string())]);
    assert_eq!(p.gone, [("note", b.to_string())]);
    assert_eq!(core.memory_reconcile().await.unwrap(), 2);
    assert_eq!(plan(&core, &alice).await, index::Plan::default());
}

#[tokio::test]
async fn unchanged_chunks_keep_their_vectors() {
    let core = testutil::core().await;
    let url = fake_embedding_server().await;
    use_model(&core, &url, 0.3).await;
    let alice = login(&core, "alice", Role::User).await;
    let body = (0..100)
        .map(|i| format!("Paragraph {i} has some words about topic{i}."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let id = note(&core, &alice, "Long", &body).await;
    core.memory_reconcile().await.unwrap();
    let all = core.memory_embed_pending().await.unwrap();
    assert!(all > 3, "{all}");

    // Adding to the end leaves the earlier chunks as they were.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    core.update_note(
        &alice,
        id,
        NoteInput {
            body: Some(format!("{body}\n\nA closing line about zebras.")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(core.memory_reconcile().await.unwrap(), 1);
    let again = core.memory_embed_pending().await.unwrap();
    assert!((1..=2).contains(&again), "{again} of {all} re-embedded");

    // Every vector, kept or new, belongs to its chunk's text.
    let rows: Vec<(String, Vec<u8>)> = core
        .db()
        .read(|c| {
            let mut st = c.prepare("SELECT text, embedding FROM memory_chunks")?;
            Ok(st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert!(rows.len() >= all);
    for (text, blob) in rows {
        let want = torg_providers::embed::normalize(fake_vec(&text));
        let sim = torg_providers::embed::dot(&want, &blob_to_vec(&blob));
        assert!(sim > 0.999, "{sim}: {text}");
    }

    // After a model change, kept vectors don't count as current.
    core.set_embedding_settings(
        &AdminCtx::local_operator(),
        EmbeddingInput {
            model: Some("fake-2".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    core.update_note(
        &alice,
        id,
        NoteInput {
            body: Some(body),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    core.memory_reconcile().await.unwrap();
    let st = core
        .memory_status(&AdminCtx::local_operator())
        .await
        .unwrap();
    assert_eq!(st.pending, st.chunks);
}
