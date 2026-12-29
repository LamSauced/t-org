//! Graph client + Microsoft OAuth against the in-memory mock.

#[allow(dead_code)]
#[path = "../src/mock_microsoft.rs"]
mod mock_microsoft;

use mock_microsoft::{CLIENT_ID, CLIENT_SECRET, MockMicrosoft};
use serde_json::json;
use torg_sync::caldav::Error;
use torg_sync::graph::GraphClient;
use torg_sync::oauth::{self, Pkce, Provider, random_state};

#[tokio::test]
async fn oauth_rotation_and_graph_crud() {
    let m = MockMicrosoft::start().await;
    let p = Provider {
        auth_url: m.auth_url(),
        token_url: m.token_url(),
        client_id: CLIENT_ID.into(),
        client_secret: Some(CLIENT_SECRET.into()),
        scopes: oauth::microsoft::SCOPES.into(),
        extra_params: vec![],
    };
    let pkce = Pkce::new();
    let url = p
        .authorize_url("http://127.0.0.1:5000/cb", &random_state(), &pkce)
        .unwrap();
    let (redirect, code, _) = m.approve(&url, "lam@contoso.com");
    let t = p
        .exchange_code(&code, &pkce.verifier, &redirect)
        .await
        .unwrap();
    assert_eq!(
        t.email.as_deref(),
        Some("lam@contoso.com"),
        "from preferred_username"
    );

    // Refresh tokens rotate: the new one is kept, the old one no longer works.
    let t2 = p.refresh(&t).await.unwrap();
    assert_ne!(t2.refresh_token, t.refresh_token);
    assert!(matches!(
        p.refresh(&t).await,
        Err(oauth::Error::InvalidGrant)
    ));

    let g = GraphClient::new(&m.graph_url(), t2.access_token.clone()).unwrap();
    let cals = g.calendars().await.unwrap();
    assert_eq!(cals.len(), 2);
    assert!(cals.iter().any(|c| c.is_default_calendar && c.can_edit));
    assert!(cals.iter().any(|c| !c.can_edit));

    // Pagination (mock pages hold 2 events).
    for i in 0..5 {
        m.add_event(
            MockMicrosoft::DEFAULT_CALENDAR,
            json!({"subject": format!("e{i}"), "start": {"dateTime": "2026-02-02T09:00:00", "timeZone": "Pacific Standard Time"},
                   "end": {"dateTime": "2026-02-02T10:00:00", "timeZone": "Pacific Standard Time"}}),
        );
    }
    let all = g
        .list_events(MockMicrosoft::DEFAULT_CALENDAR)
        .await
        .unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(all[0].start.as_ref().unwrap().time_zone, "UTC");
    assert_eq!(
        all[0].start.as_ref().unwrap().date_time,
        "2026-02-02T17:00:00.0000000"
    );
    assert_eq!(
        all[0].original_start_time_zone.as_deref(),
        Some("Pacific Standard Time")
    );

    // Create, conditional update, stale update, delete.
    let created = g
        .create_event(
            MockMicrosoft::DEFAULT_CALENDAR,
            &json!({"subject": "Created", "start": {"dateTime": "2026-02-03T09:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2026-02-03T10:00:00", "timeZone": "UTC"}}),
        )
        .await
        .unwrap();
    let ck = created.change_key.clone().unwrap();
    let updated = g
        .update_event(&created.id, &json!({"subject": "Updated"}), Some(&ck))
        .await
        .unwrap();
    assert_eq!(updated.subject.as_deref(), Some("Updated"));
    assert!(matches!(
        g.update_event(&created.id, &json!({"subject": "Stale"}), Some(&ck))
            .await,
        Err(Error::PreconditionFailed)
    ));
    g.delete_event(&created.id, None).await.unwrap();
    g.delete_event(&created.id, None).await.unwrap(); // already gone: fine
    assert!(matches!(
        g.get_event(&created.id).await,
        Err(Error::NotFound(_))
    ));

    // Read-only calendar refuses writes.
    let denied = g
        .create_event(
            MockMicrosoft::READ_ONLY_CALENDAR,
            &json!({"subject": "x", "start": {}, "end": {}}),
        )
        .await;
    assert!(
        matches!(denied, Err(Error::Server { status: 403, .. })),
        "{denied:?}"
    );

    // Series: edited and cancelled occurrences show up in instances.
    let master = m.add_event(
        MockMicrosoft::DEFAULT_CALENDAR,
        json!({"subject": "Standup", "start": {"dateTime": "2026-03-02T09:00:00", "timeZone": "W. Europe Standard Time"},
               "end": {"dateTime": "2026-03-02T09:15:00", "timeZone": "W. Europe Standard Time"},
               "recurrence": {"pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday", "wednesday"], "firstDayOfWeek": "monday"},
                              "range": {"type": "numbered", "startDate": "2026-03-02", "numberOfOccurrences": 4}}}),
    );
    m.edit_occurrence(
        &master,
        "2026-03-04T08:00:00Z",
        json!({"subject": "Standup (moved)",
        "start": {"dateTime": "2026-03-04T11:00:00", "timeZone": "W. Europe Standard Time"},
        "end": {"dateTime": "2026-03-04T11:15:00", "timeZone": "W. Europe Standard Time"}}),
    );
    m.cancel_occurrence(&master, "2026-03-09T08:00:00Z");
    let inst = g
        .instances(&master, "2026-03-01T00:00:00Z", "2026-04-01T00:00:00Z")
        .await
        .unwrap();
    let kinds: Vec<_> = inst
        .iter()
        .map(|i| (i.kind.clone().unwrap(), i.original_start.clone().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("occurrence".into(), "2026-03-02T08:00:00Z".into()),
            ("exception".into(), "2026-03-04T08:00:00Z".into()),
            ("occurrence".into(), "2026-03-11T08:00:00Z".into()),
        ]
    );

    // Revoked token → 401.
    m.revoke_all();
    assert!(matches!(g.calendars().await, Err(Error::Unauthorized)));
}
