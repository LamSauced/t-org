//! CalDAV client against a real Radicale server (skipped if Radicale is missing).

#[path = "../src/radicale.rs"]
mod radicale;

use radicale::Radicale;
use torg_sync::caldav::{Client, Credentials, Error};

fn client(r: &Radicale, user: &str, pass: &str) -> Client {
    Client::new(
        &r.url(),
        Credentials::Basic {
            username: user.into(),
            password: pass.into(),
        },
    )
    .unwrap()
}

fn event(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T090000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[tokio::test]
async fn discovery_crud_and_incremental_sync() {
    let Some(r) = Radicale::start() else { return };
    let alice = client(&r, "alice", "secret123");

    // Wrong password is reported as such.
    assert!(matches!(
        client(&r, "alice", "nope").discover().await,
        Err(Error::Unauthorized)
    ));

    // Fresh account: no calendars yet; create one and discover it.
    let cal_url = format!("{}alice/work/", r.url());
    let _ = alice.discover().await.unwrap();
    alice.make_calendar(&cal_url, "Work & Stuff").await.unwrap();
    let cals = alice.discover().await.unwrap();
    assert_eq!(cals.len(), 1, "{cals:?}");
    assert_eq!(cals[0].url, cal_url);
    assert_eq!(cals[0].name.as_deref(), Some("Work & Stuff"));
    assert!(cals[0].writable);
    assert!(cals[0].sync_token.is_some());

    // Initial sync of an empty collection.
    let initial = alice.sync_collection(&cal_url, None).await.unwrap();
    assert!(initial.changed.is_empty() && initial.deleted.is_empty());
    let token1 = initial.sync_token.unwrap();

    // Create two events; creating the same href again fails (If-None-Match: *).
    let a = format!("{cal_url}a.ics");
    let b = format!("{cal_url}b%20two.ics");
    let etag_a = alice.put(&a, &event("uid-a", "Alpha"), None).await.unwrap();
    alice.put(&b, &event("uid-b", "Beta"), None).await.unwrap();
    assert!(matches!(
        alice.put(&a, &event("uid-a", "Dup"), None).await,
        Err(Error::PreconditionFailed)
    ));

    let changes = alice
        .sync_collection(&cal_url, Some(&token1))
        .await
        .unwrap();
    let mut urls: Vec<_> = changes.changed.iter().map(|c| c.url.clone()).collect();
    urls.sort();
    assert_eq!(urls, vec![a.clone(), b.clone()]);
    let token2 = changes.sync_token.unwrap();

    let listed = alice.list(&cal_url).await.unwrap();
    assert_eq!(listed.len(), 2);
    let fetched = alice.multiget(&cal_url, &urls).await.unwrap();
    assert_eq!(fetched.len(), 2);
    assert!(fetched.iter().any(|f| f.data.contains("SUMMARY:Beta")));

    // Update with a stale ETag fails; with the current one it succeeds.
    let current = listed
        .iter()
        .find(|x| x.url == a)
        .unwrap()
        .etag
        .clone()
        .unwrap();
    if let Some(e) = &etag_a {
        assert_eq!(e, &current);
    }
    alice
        .put(&a, &event("uid-a", "Alpha v2"), Some(&current))
        .await
        .unwrap();
    assert!(matches!(
        alice
            .put(&a, &event("uid-a", "Alpha v3"), Some(&current))
            .await,
        Err(Error::PreconditionFailed)
    ));

    // Delete, then incremental sync reports one change and one deletion.
    alice.delete(&b, None).await.unwrap();
    alice.delete(&b, None).await.unwrap(); // already gone: fine
    let changes = alice
        .sync_collection(&cal_url, Some(&token2))
        .await
        .unwrap();
    assert_eq!(
        changes
            .changed
            .iter()
            .map(|c| c.url.as_str())
            .collect::<Vec<_>>(),
        vec![a.as_str()]
    );
    assert_eq!(changes.deleted, vec![b.clone()]);

    // A bogus token is detected.
    assert!(matches!(
        alice
            .sync_collection(&cal_url, Some("http://radicale.org/ns/sync/bogus"))
            .await,
        Err(Error::InvalidSyncToken)
    ));

    // Another user can't read alice's calendar.
    let bob = client(&r, "bob", "secret123");
    assert!(bob.list(&cal_url).await.is_err());
}
