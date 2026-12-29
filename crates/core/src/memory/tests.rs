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
