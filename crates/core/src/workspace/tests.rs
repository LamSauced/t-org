//! Working folder tests: confinement, create/edit/move/delete, history, permissions.

use serde_json::json;

use super::*;
use crate::testutil::{self, login};
use crate::{CoreConfig, Role};

async fn enabled(core: &Core, ctx: &UserCtx) -> PathBuf {
    let w = core
        .set_workspace(
            ctx,
            WorkspaceInput {
                enabled: true,
                path: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(w.kind, "managed");
    PathBuf::from(w.path)
}

async fn run(core: &Core, ctx: &UserCtx, name: &str, args: Value) -> (bool, String) {
    let reg = core.tool_registry(ctx).await.unwrap();
    let tz = jiff::tz::TimeZone::UTC;
    let cx = ToolCx {
        core,
        user: ctx,
        tz: &tz,
        vision: false,
    };
    reg.run(
        &cx,
        &torg_providers::ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: args.to_string(),
        },
    )
    .await
}

#[test]
fn relative_paths_stay_inside() {
    assert_eq!(
        clean_relative("a/./b/../c.txt").unwrap(),
        PathBuf::from("a/c.txt")
    );
    assert_eq!(clean_relative("").unwrap(), PathBuf::new());
    for bad in ["../x", "a/../../x", "/etc/passwd"] {
        assert!(clean_relative(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn tools_appear_only_when_on_and_risky_ones_ask() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let names = |core: &Core, a: &UserCtx| {
        let (core, a) = (core.clone(), a.clone());
        async move {
            core.list_tools(&a)
                .await
                .unwrap()
                .into_iter()
                .map(|t| (t.name, t.confirm))
                .collect::<Vec<_>>()
        }
    };
    assert!(
        !names(&core, &alice)
            .await
            .iter()
            .any(|(n, _)| n.starts_with("workspace_"))
    );
    enabled(&core, &alice).await;
    let t = names(&core, &alice).await;
    for (n, c) in [
        ("workspace_read", false),
        ("workspace_create_file", false),
        ("workspace_edit_file", true),
        ("workspace_delete", true),
        ("workspace_move", true),
    ] {
        assert!(t.contains(&(n.to_owned(), c)), "{n}: {t:?}");
    }
}

#[tokio::test]
async fn create_read_edit_move_delete_with_history() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let root = enabled(&core, &alice).await;

    let (ok, out) = run(
        &core,
        &alice,
        "workspace_create_file",
        json!({ "path": "plans/trip.md", "content": "# Trip\nDay 1: Kyoto\nDay 2: Nara\n" }),
    )
    .await;
    assert!(ok, "{out}");
    assert_eq!(
        std::fs::read_to_string(root.join("plans/trip.md")).unwrap(),
        "# Trip\nDay 1: Kyoto\nDay 2: Nara\n"
    );
    // Never overwrites.
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_create_file",
        json!({ "path": "plans/trip.md", "content": "x" }),
    )
    .await;
    assert!(!ok && out.contains("already exists"), "{out}");

    let (ok, out) = run(&core, &alice, "workspace_list", json!({})).await;
    assert!(
        ok && out.contains("\"plans\"") && out.contains("folder"),
        "{out}"
    );
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_read",
        json!({ "path": "plans/trip.md" }),
    )
    .await;
    assert!(ok && out.contains("Day 2: Nara"), "{out}");

    // Edits: the approval shows a diff; ambiguous or missing text is refused.
    let reg = core.tool_registry(&alice).await.unwrap();
    let tz = jiff::tz::TimeZone::UTC;
    let cx = ToolCx {
        core: &core,
        user: &alice,
        tz: &tz,
        vision: false,
    };
    let edit = torg_providers::ToolCall {
        id: "e".into(),
        name: "workspace_edit_file".into(),
        arguments: json!({ "path": "plans/trip.md", "edits": [{ "find": "Day 2: Nara", "replace": "Day 2: Osaka" }] }).to_string(),
    };
    let summary = reg.describe(&cx, &edit).await.unwrap();
    assert!(
        summary.contains("-Day 2: Nara") && summary.contains("+Day 2: Osaka"),
        "{summary}"
    );
    assert!(
        std::fs::read_to_string(root.join("plans/trip.md"))
            .unwrap()
            .contains("Nara"),
        "describing changes nothing"
    );
    let (ok, out) = reg.run(&cx, &edit).await;
    assert!(ok, "{out}");
    assert!(
        std::fs::read_to_string(root.join("plans/trip.md"))
            .unwrap()
            .contains("Day 2: Osaka")
    );
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_edit_file",
        json!({ "path": "plans/trip.md", "edits": [{ "find": "Day", "replace": "D" }] }),
    )
    .await;
    assert!(!ok && out.contains("appears 2 times"), "{out}");
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_edit_file",
        json!({ "path": "plans/trip.md", "edits": [{ "find": "Paris", "replace": "x" }] }),
    )
    .await;
    assert!(!ok && out.contains("isn't in the file"), "{out}");

    let (ok, _) = run(
        &core,
        &alice,
        "workspace_move",
        json!({ "from": "plans/trip.md", "to": "archive/japan.md" }),
    )
    .await;
    assert!(ok && root.join("archive/japan.md").is_file() && !root.join("plans/trip.md").exists());
    let (ok, _) = run(
        &core,
        &alice,
        "workspace_delete",
        json!({ "path": "archive/japan.md" }),
    )
    .await;
    assert!(ok && !root.join("archive/japan.md").exists());

    // Earlier versions were kept (before the edit, before the delete).
    let hist: Vec<String> = std::fs::read_dir(core.history_dir(alice.user_id()))
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    assert_eq!(hist.len(), 2, "{hist:?}");
    assert!(hist.iter().any(|h| h.contains("Nara")) && hist.iter().any(|h| h.contains("Osaka")));
}

#[tokio::test]
async fn escapes_are_refused() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let root = enabled(&core, &alice).await;
    let outside = core.data_dir().join("secret.txt");
    std::fs::write(&outside, "top secret").unwrap();
    for path in ["../secret.txt", "../../t-org.db", "/etc/passwd"] {
        let (ok, out) = run(&core, &alice, "workspace_read", json!({ "path": path })).await;
        assert!(!ok, "{path}: {out}");
    }
    #[cfg(unix)]
    {
        // A link inside the folder pointing outside it.
        std::os::unix::fs::symlink(core.data_dir(), root.join("escape")).unwrap();
        let (ok, out) = run(
            &core,
            &alice,
            "workspace_read",
            json!({ "path": "escape/secret.txt" }),
        )
        .await;
        assert!(!ok && out.contains("outside"), "{out}");
        let (ok, out) = run(
            &core,
            &alice,
            "workspace_create_file",
            json!({ "path": "escape/new.txt", "content": "x" }),
        )
        .await;
        assert!(!ok && out.contains("outside"), "{out}");
        assert!(!core.data_dir().join("new.txt").exists());
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
        let (ok, out) = run(
            &core,
            &alice,
            "workspace_edit_file",
            json!({ "path": "link.txt", "content": "pwned" }),
        )
        .await;
        assert!(!ok, "{out}");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "top secret");
    }
    // Users' folders are separate.
    let bob = login(&core, "bob", Role::User).await;
    let bob_root = enabled(&core, &bob).await;
    assert_ne!(root, bob_root);
}

#[tokio::test]
async fn only_admins_with_the_operator_switch_choose_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().display().to_string();
    let core = testutil::core().await;
    let admin = login(&core, "root", Role::Admin).await;
    let err = core
        .set_workspace(
            &admin,
            WorkspaceInput {
                enabled: true,
                path: Some(path.clone()),
            },
        )
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("--allow-folders"), "{err}");

    let core = testutil::core_with(CoreConfig {
        allow_folders: true,
        ..Default::default()
    })
    .await;
    let admin = login(&core, "root", Role::Admin).await;
    let alice = login(&core, "alice", Role::User).await;
    assert!(
        core.set_workspace(
            &alice,
            WorkspaceInput {
                enabled: true,
                path: Some(path.clone())
            }
        )
        .await
        .is_err()
    );
    assert!(
        core.set_workspace(
            &admin,
            WorkspaceInput {
                enabled: true,
                path: Some("relative/dir".into())
            }
        )
        .await
        .is_err()
    );
    assert!(
        core.set_workspace(
            &admin,
            WorkspaceInput {
                enabled: true,
                path: Some("/".into())
            }
        )
        .await
        .is_err()
    );
    let w = core
        .set_workspace(
            &admin,
            WorkspaceInput {
                enabled: true,
                path: Some(path.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(w.kind, "folder");
    std::fs::write(dir.path().join("existing.txt"), "hello from disk").unwrap();
    let (ok, out) = run(
        &core,
        &admin,
        "workspace_read",
        json!({ "path": "existing.txt" }),
    )
    .await;
    assert!(ok && out.contains("hello from disk"), "{out}");
}

#[tokio::test]
async fn uploaded_files_can_be_read_and_saved() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let pdf = crate::textract::tests::minimal_pdf("Quarterly revenue up 12 percent");
    let f = core
        .upload_file(&alice, "q4.pdf", Some("application/pdf"), pdf)
        .await
        .unwrap();
    let (ok, out) = run(&core, &alice, "file_read", json!({ "file_id": f.id })).await;
    assert!(
        ok && out.contains("Quarterly revenue up 12 percent"),
        "{out}"
    );
    let bob = login(&core, "bob", Role::User).await;
    let (ok, out) = run(&core, &bob, "file_read", json!({ "file_id": f.id })).await;
    assert!(!ok && out.contains("not found"), "{out}");

    // Long text is paged.
    let long = "word ".repeat(10_000);
    let t = core
        .upload_file(&alice, "long.txt", None, long.into_bytes())
        .await
        .unwrap();
    let (_, out) = run(&core, &alice, "file_read", json!({ "file_id": t.id })).await;
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["next_offset"], crate::files::READ_PAGE);
    let (_, out) = run(
        &core,
        &alice,
        "file_read",
        json!({ "file_id": t.id, "offset": crate::files::READ_PAGE * 2 }),
    )
    .await;
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("next_offset").is_none());

    let root = enabled(&core, &alice).await;
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_save_upload",
        json!({ "file_id": f.id, "path": "reports/q4.pdf" }),
    )
    .await;
    assert!(ok, "{out}");
    assert!(root.join("reports/q4.pdf").is_file());
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_read",
        json!({ "path": "reports/q4.pdf" }),
    )
    .await;
    assert!(ok && out.contains("Quarterly revenue"), "{out}");
}

#[tokio::test]
async fn versions_list_restore_and_prune() {
    let core = testutil::core().await;
    let alice = login(&core, "alice", Role::User).await;
    let bob = login(&core, "bob", Role::User).await;
    let root = enabled(&core, &alice).await;
    enabled(&core, &bob).await;
    core.workspace_create(&alice, "list.md", b"- milk\n".to_vec())
        .await
        .unwrap();
    let edit = |c: &str| Edit::Replace(c.to_owned());
    core.workspace_edit(&alice, "list.md", &edit("- milk\n- eggs\n"))
        .await
        .unwrap();
    core.workspace_edit(&alice, "list.md", &edit("- milk\n- eggs\n- tea\n"))
        .await
        .unwrap();
    core.workspace_delete(&alice, "list.md").await.unwrap();

    let vs = core
        .workspace_versions(&alice, Some("list.md"))
        .await
        .unwrap();
    assert_eq!(
        vs.iter().map(|v| v.reason.as_str()).collect::<Vec<_>>(),
        ["delete", "edit", "edit"]
    );
    assert!(vs.iter().all(|v| !v.exists_now));
    assert!(
        core.workspace_versions(&bob, None)
            .await
            .unwrap()
            .is_empty(),
        "per user"
    );
    assert!(
        matches!(
            core.workspace_restore(&bob, vs[0].id).await,
            Err(Error::NotFound)
        ),
        "bob can't restore alice's versions"
    );

    // Bring back the deleted file (the latest content).
    let restore = |id: Uuid| json!({ "version_id": id.to_string() });
    let reg = core.tool_registry(&alice).await.unwrap();
    let tz = jiff::tz::TimeZone::UTC;
    let cx = ToolCx {
        core: &core,
        user: &alice,
        tz: &tz,
        vision: false,
    };
    let call = |args: Value| torg_providers::ToolCall {
        id: "1".into(),
        name: "workspace_restore".into(),
        arguments: args.to_string(),
    };
    assert!(reg.needs_confirm("workspace_restore") && !reg.needs_confirm("workspace_history"));
    let summary = reg.describe(&cx, &call(restore(vs[0].id))).await.unwrap();
    assert!(
        summary.starts_with("Bring back deleted list.md"),
        "{summary}"
    );
    let (ok, out) = run(&core, &alice, "workspace_restore", restore(vs[0].id)).await;
    assert!(ok, "{out}");
    assert_eq!(
        std::fs::read_to_string(root.join("list.md")).unwrap(),
        "- milk\n- eggs\n- tea\n"
    );

    // Restore the first version over the current file: shows a diff, keeps the current one.
    let summary = reg.describe(&cx, &call(restore(vs[2].id))).await.unwrap();
    assert!(
        summary.contains("-- eggs") && summary.contains("-- tea"),
        "{summary}"
    );
    run(&core, &alice, "workspace_restore", restore(vs[2].id)).await;
    assert_eq!(
        std::fs::read_to_string(root.join("list.md")).unwrap(),
        "- milk\n"
    );
    let latest = &core
        .workspace_versions(&alice, Some("list.md"))
        .await
        .unwrap()[0];
    assert_eq!(latest.reason, "restore");
    assert!(latest.exists_now);
    // …so the restore itself can be undone.
    core.workspace_restore(&alice, latest.id).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("list.md")).unwrap(),
        "- milk\n- eggs\n- tea\n"
    );

    // The assistant's listing.
    let (ok, out) = run(
        &core,
        &alice,
        "workspace_history",
        json!({ "path": "list.md" }),
    )
    .await;
    assert!(
        ok && out.contains("\"before\":\"restore\"") && out.contains("version_id"),
        "{out}"
    );

    // Only the newest HISTORY_KEEP are kept, copies included.
    let dir = core.history_dir(alice.user_id());
    for i in 0..HISTORY_KEEP + 3 {
        core.workspace_edit(&alice, "list.md", &edit(&format!("v{i}\n")))
            .await
            .unwrap();
    }
    assert_eq!(
        core.workspace_versions(&alice, None).await.unwrap().len(),
        HISTORY_KEEP
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), HISTORY_KEEP);
}
