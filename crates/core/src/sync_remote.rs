//! Connectors behind the sync engine: CalDAV, Google Calendar v3, and Microsoft Graph.
//! The engine only sees resources (href + etag) holding the items of one UID.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use torg_calendar::model::{parse_calendar, write_calendar};
use torg_calendar::{ItemData, ItemKind, When};
use torg_sync::caldav::{self, Client, RemoteCalendar, RemoteResource};
use torg_sync::google::GoogleClient;
use torg_sync::google::map::{self as gmap, GoogleEvent};
use torg_sync::graph::GraphClient;
use torg_sync::graph::map::{self, GraphEvent};
use uuid::Uuid;

use crate::calendar::Item;

pub(crate) type RResult<T> = std::result::Result<T, caldav::Error>;

/// Window in which recurring Outlook series are checked for edited/cancelled occurrences.
const INSTANCE_PAST: SignedDuration = SignedDuration::from_hours(24 * 180);
const INSTANCE_FUTURE: SignedDuration = SignedDuration::from_hours(24 * 730);
/// Extra margin when asking Graph for instances (moved occurrences).
const INSTANCE_MARGIN: SignedDuration = SignedDuration::from_hours(24 * 31);

pub(crate) struct Known {
    pub href: String,
    pub etag: Option<String>,
}

pub(crate) struct Fetched {
    pub href: String,
    pub etag: Option<String>,
    pub items: Vec<(ItemKind, ItemData)>,
}

pub(crate) struct Changes {
    pub changed: Vec<RemoteResource>,
    pub deleted: Vec<String>,
    pub token: Option<String>,
}

pub(crate) enum Remote {
    Dav(Client),
    Google(GoogleRemote),
    Graph(GraphRemote),
}

pub(crate) struct GoogleRemote {
    pub client: GoogleClient,
    pub user_tz: String,
    cache: Mutex<HashMap<String, (GoogleEvent, Vec<GoogleEvent>)>>,
}

impl GoogleRemote {
    pub fn new(client: GoogleClient, user_tz: String) -> Self {
        Self {
            client,
            user_tz,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

pub(crate) struct GraphRemote {
    pub client: GraphClient,
    /// User's zone, for all-day/floating values (Graph has no zone-less times).
    pub user_tz: String,
    /// Events and their instances read while listing, reused when fetching.
    cache: Mutex<HashMap<String, (GraphEvent, Vec<GraphEvent>)>>,
}

impl GraphRemote {
    pub fn new(client: GraphClient, user_tz: String) -> Self {
        Self {
            client,
            user_tz,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

fn window() -> (Timestamp, Timestamp) {
    let now = Timestamp::now();
    (now - INSTANCE_PAST, now + INSTANCE_FUTURE)
}

fn rfc3339(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// ETag for a series master that also changes when an occurrence is edited
/// or cancelled (Graph doesn't reliably bump the master's changeKey).
fn composite_etag(master: &GraphEvent, instances: &[GraphEvent]) -> String {
    let mut h = Sha256::new();
    h.update(master.change_key.as_deref().unwrap_or(""));
    for i in instances {
        h.update(b"|");
        h.update(i.original_start.as_deref().unwrap_or(""));
        h.update(i.kind.as_deref().unwrap_or(""));
        h.update(i.change_key.as_deref().unwrap_or(""));
        h.update(i.start.as_ref().map(|s| s.date_time.as_str()).unwrap_or(""));
        h.update(i.subject.as_deref().unwrap_or(""));
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// ETag for a Google recurring series that changes when either the master or any exception changes.
fn google_composite_etag(master: &GoogleEvent, exceptions: &[GoogleEvent]) -> String {
    let mut h = Sha256::new();
    h.update(master.etag.as_deref().unwrap_or(""));
    for e in exceptions {
        h.update(b"|");
        h.update(e.id.as_bytes());
        h.update(e.etag.as_deref().unwrap_or("").as_bytes());
        h.update(e.status.as_deref().unwrap_or("").as_bytes());
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

fn google_cal_id(url: &str) -> RResult<String> {
    GoogleClient::calendar_id_from_url(url)
        .ok_or_else(|| caldav::Error::Protocol(format!("not a Google calendar URL: {url}")))
}

fn google_ev_id(url: &str) -> RResult<(String, String)> {
    GoogleClient::event_id_from_url(url)
        .ok_or_else(|| caldav::Error::Protocol(format!("not a Google event URL: {url}")))
}

fn normalize_color(c: Option<String>) -> Option<String> {
    c.filter(|c| {
        c.len() >= 7 && c.starts_with('#') && c[1..7].bytes().all(|b| b.is_ascii_hexdigit())
    })
    .map(|c| c[..7].to_ascii_lowercase())
}

/// A stored etag usable as a Graph/Google change key (composite etags are not).
fn change_key(etag: Option<&str>) -> Option<&str> {
    etag.filter(|e| !e.starts_with("sha256:"))
}

fn graph_id(url: &str) -> RResult<String> {
    GraphClient::id_from_url(url)
        .ok_or_else(|| caldav::Error::Protocol(format!("not a Graph URL: {url}")))
}

fn ensure_slash(u: &str) -> String {
    if u.ends_with('/') {
        u.to_owned()
    } else {
        format!("{u}/")
    }
}

impl Remote {
    pub async fn discover(&self) -> RResult<Vec<RemoteCalendar>> {
        match self {
            Remote::Dav(c) => c.discover().await,
            Remote::Google(g) => Ok(g
                .client
                .calendars()
                .await?
                .into_iter()
                .map(|cal| {
                    let writable = cal.is_writable();
                    let name = Some(cal.display_name().to_owned());
                    RemoteCalendar {
                        url: g.client.calendar_url(&cal.id),
                        name,
                        color: normalize_color(cal.background_color),
                        components: vec!["VEVENT".into()],
                        ctag: None,
                        sync_token: None,
                        writable,
                    }
                })
                .collect()),
            Remote::Graph(g) => Ok(g
                .client
                .calendars()
                .await?
                .into_iter()
                .map(|cal| RemoteCalendar {
                    url: g.client.calendar_url(&cal.id),
                    name: Some(cal.name),
                    color: cal
                        .hex_color
                        .filter(|c| c.len() == 7 && c.starts_with('#'))
                        .map(|c| c.to_ascii_lowercase()),
                    components: vec!["VEVENT".into()],
                    ctag: None,
                    sync_token: None,
                    writable: cal.can_edit,
                })
                .collect()),
        }
    }

    pub async fn calendar_info(&self, url: &str) -> RResult<RemoteCalendar> {
        match self {
            Remote::Dav(c) => c.calendar_info(url).await,
            Remote::Google(g) => {
                let cal = g.client.calendar(&google_cal_id(url)?).await?;
                let writable = cal.is_writable();
                let name = Some(cal.display_name().to_owned());
                Ok(RemoteCalendar {
                    url: g.client.calendar_url(&cal.id),
                    name,
                    color: normalize_color(cal.background_color),
                    components: vec!["VEVENT".into()],
                    ctag: None,
                    sync_token: None,
                    writable,
                })
            }
            Remote::Graph(g) => {
                let cal = g.client.calendar(&graph_id(url)?).await?;
                Ok(RemoteCalendar {
                    url: g.client.calendar_url(&cal.id),
                    name: Some(cal.name),
                    color: cal
                        .hex_color
                        .filter(|c| c.len() == 7 && c.starts_with('#'))
                        .map(|c| c.to_ascii_lowercase()),
                    components: vec!["VEVENT".into()],
                    ctag: None,
                    sync_token: None,
                    writable: cal.can_edit,
                })
            }
        }
    }

    /// Changed and deleted resources since the last sync (`token`), plus the new token.
    pub async fn changes(
        &self,
        cal_url: &str,
        token: Option<&str>,
        known: &[Known],
    ) -> RResult<Changes> {
        let deleted_from = |present: &HashSet<&str>| -> Vec<String> {
            known
                .iter()
                .filter(|k| !present.contains(k.href.as_str()))
                .map(|k| k.href.clone())
                .collect()
        };
        match self {
            Remote::Dav(c) => {
                match c.sync_collection(cal_url, token).await {
                    Ok(ch) if token.is_some() => {
                        return Ok(Changes {
                            changed: ch.changed,
                            deleted: ch.deleted,
                            token: ch.sync_token,
                        });
                    }
                    Ok(ch) => {
                        // Initial sync: everything is "changed"; anything we knew that's missing was deleted.
                        let present: HashSet<&str> =
                            ch.changed.iter().map(|c| c.url.as_str()).collect();
                        let deleted = deleted_from(&present);
                        return Ok(Changes {
                            changed: ch.changed,
                            deleted,
                            token: ch.sync_token,
                        });
                    }
                    Err(caldav::Error::InvalidSyncToken) => {}
                    Err(caldav::Error::Server {
                        status: 400 | 403 | 405 | 501,
                        ..
                    }) => {}
                    Err(e) => return Err(e),
                }
                // Full listing (no/invalid token, or no sync-collection support).
                let token = c.calendar_info(cal_url).await?.sync_token;
                let listed = c.list(cal_url).await?;
                let present: HashSet<&str> = listed.iter().map(|c| c.url.as_str()).collect();
                let deleted = deleted_from(&present);
                Ok(Changes {
                    changed: listed,
                    deleted,
                    token,
                })
            }
            Remote::Google(g) => {
                let cal_id = google_cal_id(cal_url)?;
                let mut used_token = token;
                let list = match g.client.list_events(&cal_id, token).await {
                    Ok(l) => l,
                    Err(caldav::Error::InvalidSyncToken) => {
                        used_token = None;
                        g.client.list_events(&cal_id, None).await?
                    }
                    Err(e) => return Err(e),
                };
                if used_token.is_none() {
                    let mut masters: Vec<GoogleEvent> = Vec::new();
                    let mut exceptions: HashMap<String, Vec<GoogleEvent>> = HashMap::new();
                    for ev in list.items {
                        if let Some(mid) = &ev.recurring_event_id {
                            exceptions.entry(mid.clone()).or_default().push(ev);
                        } else if ev.status.as_deref() != Some("cancelled") {
                            masters.push(ev);
                        }
                    }
                    let mut changed = Vec::new();
                    let mut cache = HashMap::new();
                    for master in masters {
                        let ex = exceptions.remove(&master.id).unwrap_or_default();
                        let etag = if !master.recurrence.is_empty() {
                            Some(google_composite_etag(&master, &ex))
                        } else {
                            master.etag.clone()
                        };
                        let href = g.client.event_url(&cal_id, &master.id);
                        cache.insert(master.id.clone(), (master, ex));
                        changed.push(RemoteResource { url: href, etag });
                    }
                    let present: HashSet<&str> = changed.iter().map(|c| c.url.as_str()).collect();
                    let deleted = deleted_from(&present);
                    *g.cache.lock().unwrap_or_else(|e| e.into_inner()) = cache;
                    Ok(Changes {
                        changed,
                        deleted,
                        token: list.next_sync_token,
                    })
                } else {
                    // Incremental sync: map modified/cancelled exception instances back to
                    // their series master with `etag: None` so `fetch()` reloads the whole series.
                    let mut changed_map: HashMap<String, Option<String>> = HashMap::new();
                    let mut deleted_set: HashSet<String> = HashSet::new();
                    for ev in list.items {
                        if let Some(mid) = &ev.recurring_event_id {
                            let href = g.client.event_url(&cal_id, mid);
                            if !deleted_set.contains(&href) {
                                changed_map.insert(href, None);
                            }
                        } else {
                            let href = g.client.event_url(&cal_id, &ev.id);
                            if ev.status.as_deref() == Some("cancelled") {
                                changed_map.remove(&href);
                                deleted_set.insert(href);
                            } else {
                                deleted_set.remove(&href);
                                let etag = if !ev.recurrence.is_empty() {
                                    None
                                } else {
                                    ev.etag.clone()
                                };
                                changed_map.insert(href, etag);
                            }
                        }
                    }
                    let changed = changed_map
                        .into_iter()
                        .map(|(url, etag)| RemoteResource { url, etag })
                        .collect();
                    let deleted = deleted_set.into_iter().collect();
                    Ok(Changes {
                        changed,
                        deleted,
                        token: list.next_sync_token,
                    })
                }
            }
            Remote::Graph(g) => {
                // Graph: full listing each time; ETags are change keys (composite for series).
                let (from, to) = window();
                let events = g.client.list_events(&graph_id(cal_url)?).await?;
                let mut changed = Vec::new();
                let mut cache = HashMap::new();
                for ev in events {
                    if matches!(ev.kind.as_deref(), Some("occurrence" | "exception")) {
                        continue;
                    }
                    let href = g.client.event_url(&ev.id);
                    let (etag, instances) =
                        if ev.kind.as_deref() == Some("seriesMaster") || ev.recurrence.is_some() {
                            let inst = g
                                .client
                                .instances(
                                    &ev.id,
                                    &rfc3339(from - INSTANCE_MARGIN),
                                    &rfc3339(to + INSTANCE_MARGIN),
                                )
                                .await?;
                            (composite_etag(&ev, &inst), inst)
                        } else {
                            (ev.change_key.clone().unwrap_or_default(), Vec::new())
                        };
                    changed.push(RemoteResource {
                        url: href,
                        etag: Some(etag),
                    });
                    cache.insert(ev.id.clone(), (ev, instances));
                }
                let present: HashSet<&str> = changed.iter().map(|c| c.url.as_str()).collect();
                let deleted = deleted_from(&present);
                *g.cache.lock().unwrap_or_else(|e| e.into_inner()) = cache;
                Ok(Changes {
                    changed,
                    deleted,
                    token: None,
                })
            }
        }
    }

    /// Fetch and convert resources. `uid_of` maps known hrefs to local UIDs.
    /// Returns the items plus descriptions of resources that couldn't be read.
    pub async fn fetch(
        &self,
        cal_url: &str,
        hrefs: &[String],
        uid_of: &HashMap<String, String>,
    ) -> RResult<(Vec<Fetched>, Vec<String>)> {
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        match self {
            Remote::Dav(c) => {
                for f in c.multiget(cal_url, hrefs).await? {
                    match parse_calendar(&f.data) {
                        Ok(p) if p.items.is_empty() => {} // e.g. a VJOURNAL-only resource
                        Ok(p) => {
                            let uid = &p.items[0].1.uid;
                            if p.items.iter().any(|(_, d)| &d.uid != uid) {
                                skipped.push(format!("{}: contains more than one UID", f.url));
                            } else {
                                out.push(Fetched {
                                    href: f.url,
                                    etag: f.etag,
                                    items: p.items,
                                });
                            }
                        }
                        Err(e) => skipped.push(format!("{}: {e}", f.url)),
                    }
                }
            }
            Remote::Google(g) => {
                for href in hrefs {
                    let (cal_id, ev_id) = google_ev_id(href)?;
                    let cached = g
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&ev_id);
                    let (master, exceptions) = match cached {
                        Some(x) => x,
                        None => {
                            let ev = g.client.get_event(&cal_id, &ev_id).await?;
                            let ex = if !ev.recurrence.is_empty() {
                                g.client
                                    .list_instances(&cal_id, &ev_id, None, None)
                                    .await?
                                    .into_iter()
                                    .filter(|i| {
                                        i.recurring_event_id.as_deref() == Some(ev_id.as_str())
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            (ev, ex)
                        }
                    };
                    let uid = uid_of
                        .get(href)
                        .cloned()
                        .or_else(|| master.ical_uid.clone())
                        .unwrap_or_else(|| master.id.clone());
                    let etag = if !master.recurrence.is_empty() {
                        Some(google_composite_etag(&master, &exceptions))
                    } else {
                        master.etag.clone()
                    };
                    match google_items(&master, &exceptions, &uid) {
                        Ok(items) => out.push(Fetched {
                            href: href.clone(),
                            etag,
                            items,
                        }),
                        Err(e) => skipped.push(format!(
                            "{}: {e}",
                            master.summary.as_deref().unwrap_or(&master.id)
                        )),
                    }
                }
            }
            Remote::Graph(g) => {
                for href in hrefs {
                    let id = graph_id(href)?;
                    let cached = g
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    let (ev, instances) = match cached {
                        Some(x) => x,
                        None => {
                            let ev = g.client.get_event(&id).await?;
                            let (from, to) = window();
                            let inst = if ev.recurrence.is_some() {
                                g.client
                                    .instances(
                                        &id,
                                        &rfc3339(from - INSTANCE_MARGIN),
                                        &rfc3339(to + INSTANCE_MARGIN),
                                    )
                                    .await?
                            } else {
                                Vec::new()
                            };
                            (ev, inst)
                        }
                    };
                    let uid = uid_of
                        .get(href)
                        .cloned()
                        .or_else(|| ev.ical_uid.clone())
                        .unwrap_or_else(|| ev.id.clone());
                    let etag = if ev.recurrence.is_some() {
                        Some(composite_etag(&ev, &instances))
                    } else {
                        ev.change_key.clone()
                    };
                    match graph_items(&ev, &instances, &uid) {
                        Ok(items) => out.push(Fetched {
                            href: href.clone(),
                            etag,
                            items,
                        }),
                        Err(e) => skipped
                            .push(format!("{}: {e}", ev.subject.as_deref().unwrap_or(&ev.id))),
                    }
                }
            }
        }
        Ok((out, skipped))
    }

    /// Create or update the resource holding `items` (one UID group).
    /// Returns the href and the new ETag (if known).
    pub async fn put(
        &self,
        cal_url: &str,
        existing: Option<&Known>,
        items: &[Item],
    ) -> RResult<(String, Option<String>)> {
        match self {
            Remote::Dav(c) => {
                let refs: Vec<_> = items.iter().map(|i| (i.kind, &i.data)).collect();
                let ics = write_calendar(None, &refs, Timestamp::now());
                let href = match existing {
                    Some(k) => k.href.clone(),
                    None => format!("{}{}.ics", ensure_slash(cal_url), Uuid::now_v7()),
                };
                let if_match = existing.map(|k| k.etag.as_deref().unwrap_or("*"));
                let mut result = c.put(&href, &ics, if_match).await;
                if matches!(result, Err(caldav::Error::NotFound(_))) && existing.is_some() {
                    // Gone on the server without us noticing: create it again.
                    result = c.put(&href, &ics, None).await;
                }
                Ok((href, result?))
            }
            Remote::Google(g) => google_put(g, cal_url, existing, items).await,
            Remote::Graph(g) => graph_put(g, cal_url, existing, items).await,
        }
    }

    pub async fn delete(&self, href: &str, etag: Option<&str>) -> RResult<()> {
        match self {
            Remote::Dav(c) => c.delete(href, etag).await,
            Remote::Google(g) => {
                let (cal_id, ev_id) = google_ev_id(href)?;
                g.client
                    .delete_event(&cal_id, &ev_id, change_key(etag))
                    .await
            }
            Remote::Graph(g) => {
                g.client
                    .delete_event(&graph_id(href)?, change_key(etag))
                    .await
            }
        }
    }
}

/// A Graph event (+ its instances, for series) as the items of one UID.
fn graph_items(
    ev: &GraphEvent,
    instances: &[GraphEvent],
    uid: &str,
) -> Result<Vec<(ItemKind, ItemData)>, map::MapError> {
    let mut master = map::from_graph(ev, uid)?;
    let mut items = Vec::new();
    if master.rrule.is_some() {
        let mut seen = HashSet::new();
        for inst in instances {
            let rid = map::occurrence_id(inst, ev)?;
            seen.insert(rid.clone());
            if inst.kind.as_deref() == Some("exception") {
                items.push((ItemKind::Event, map::from_graph_instance(inst, ev, uid)?));
            }
        }
        // Expected occurrences Graph didn't return were cancelled.
        let (from, to) = window();
        let tz = jiff::tz::TimeZone::get(&master_tz(&master)).unwrap_or(jiff::tz::TimeZone::UTC);
        let expected = master
            .recurrence()
            .map(|r| r.between(from, to, &tz, 5000))
            .transpose()
            .map_err(|e| map::MapError(e.to_string()))?;
        for occ in expected.unwrap_or_default() {
            if !seen.contains(&occ) {
                master.exdates.push(occ);
            }
        }
    }
    items.insert(0, (ItemKind::Event, master));
    Ok(items)
}

fn master_tz(d: &ItemData) -> String {
    match &d.start {
        Some(When::Zoned { tz, .. }) => tz.clone(),
        _ => "UTC".into(),
    }
}

async fn graph_put(
    g: &GraphRemote,
    cal_url: &str,
    existing: Option<&Known>,
    items: &[Item],
) -> RResult<(String, Option<String>)> {
    let master = items
        .iter()
        .find(|i| i.data.recurrence_id.is_none())
        .ok_or_else(|| {
            caldav::Error::Unsupported(
                "an edited occurrence without its series can't be sent to Outlook".into(),
            )
        })?;
    if master.kind != ItemKind::Event {
        return Err(caldav::Error::Unsupported(
            "tasks are not synced to Outlook calendars".into(),
        ));
    }
    let body =
        map::to_graph(&master.data, &g.user_tz).map_err(|e| caldav::Error::Unsupported(e.0))?;
    let mut ev = None;
    if let Some(k) = existing {
        match g
            .client
            .update_event(&graph_id(&k.href)?, &body, change_key(k.etag.as_deref()))
            .await
        {
            Ok(e) => ev = Some(e),
            Err(caldav::Error::NotFound(_)) => {} // deleted remotely meanwhile: recreate
            Err(e) => return Err(e),
        }
    }
    let ev = match ev {
        Some(e) => e,
        None => g.client.create_event(&graph_id(cal_url)?, &body).await?,
    };
    let overrides: Vec<&Item> = items
        .iter()
        .filter(|i| i.data.recurrence_id.is_some())
        .collect();
    let series = master.data.rrule.is_some();
    if series && (!overrides.is_empty() || !master.data.exdates.is_empty()) {
        // Edited/cancelled occurrences are separate instances in Graph.
        let (from, to) = window();
        let instances = g
            .client
            .instances(
                &ev.id,
                &rfc3339(from - INSTANCE_MARGIN),
                &rfc3339(to + INSTANCE_MARGIN),
            )
            .await?;
        let mut by_rid: HashMap<When, &GraphEvent> = HashMap::new();
        for inst in &instances {
            if let Ok(rid) = map::occurrence_id(inst, &ev) {
                by_rid.insert(rid, inst);
            }
        }
        for o in overrides {
            let rid = o.data.recurrence_id.as_ref().expect("filtered");
            if let Some(inst) = by_rid.get(rid) {
                let body = map::to_graph(&o.data, &g.user_tz)
                    .map_err(|e| caldav::Error::Unsupported(e.0))?;
                let mut patch = body;
                patch.as_object_mut().expect("object").remove("recurrence");
                g.client.update_event(&inst.id, &patch, None).await?;
            }
        }
        for ex in &master.data.exdates {
            if let Some(inst) = by_rid.get(ex) {
                g.client.delete_event(&inst.id, None).await?;
            }
        }
    }
    let href = g.client.event_url(&ev.id);
    // Series get a composite ETag on the next listing; leaving it unknown makes the
    // next pull re-read the series once (identical content), which is harmless.
    let etag = if series { None } else { ev.change_key };
    Ok((href, etag))
}

fn google_items(
    master_ev: &GoogleEvent,
    exceptions: &[GoogleEvent],
    uid: &str,
) -> Result<Vec<(ItemKind, ItemData)>, gmap::MapError> {
    let mut master = gmap::from_google(master_ev, uid)?;
    let mut items = Vec::new();
    for inst in exceptions {
        if inst.status.as_deref() == Some("cancelled") {
            if let Ok(rid) = gmap::occurrence_id(inst, master_ev)
                && !master.exdates.contains(&rid)
            {
                master.exdates.push(rid);
            }
        } else {
            let mut item = gmap::from_google(inst, uid)?;
            if item.recurrence_id.is_none() {
                item.recurrence_id = gmap::occurrence_id(inst, master_ev).ok();
            }
            items.push((ItemKind::Event, item));
        }
    }
    items.insert(0, (ItemKind::Event, master));
    Ok(items)
}

async fn google_put(
    g: &GoogleRemote,
    cal_url: &str,
    existing: Option<&Known>,
    items: &[Item],
) -> RResult<(String, Option<String>)> {
    let master = items
        .iter()
        .find(|i| i.data.recurrence_id.is_none())
        .ok_or_else(|| {
            caldav::Error::Unsupported(
                "an edited occurrence without its series can't be sent to Google".into(),
            )
        })?;
    if master.kind != ItemKind::Event {
        return Err(caldav::Error::Unsupported(
            "tasks are not synced to Google calendars".into(),
        ));
    }
    let cal_id = google_cal_id(cal_url)?;
    let body =
        gmap::to_google(&master.data, &g.user_tz).map_err(|e| caldav::Error::Unsupported(e.0))?;
    let mut ev = None;
    if let Some(k) = existing {
        let (k_cal, k_ev) = google_ev_id(&k.href)?;
        match g
            .client
            .update_event(&k_cal, &k_ev, &body, change_key(k.etag.as_deref()))
            .await
        {
            Ok(e) => ev = Some(e),
            Err(caldav::Error::NotFound(_)) => {} // deleted remotely meanwhile: recreate
            Err(e) => return Err(e),
        }
    }
    let ev = match ev {
        Some(e) => e,
        None => g.client.create_event(&cal_id, &body).await?,
    };
    let overrides: Vec<&Item> = items
        .iter()
        .filter(|i| i.data.recurrence_id.is_some())
        .collect();
    let series = master.data.rrule.is_some();
    if series && (!overrides.is_empty() || !master.data.exdates.is_empty()) {
        let (from, to) = window();
        let instances = g
            .client
            .list_instances(
                &cal_id,
                &ev.id,
                Some(&rfc3339(from - INSTANCE_MARGIN)),
                Some(&rfc3339(to + INSTANCE_MARGIN)),
            )
            .await?;
        let mut by_rid: HashMap<When, &GoogleEvent> = HashMap::new();
        for inst in &instances {
            if let Ok(rid) = gmap::occurrence_id(inst, &ev) {
                by_rid.insert(rid, inst);
            }
        }
        for o in overrides {
            let rid = o.data.recurrence_id.as_ref().expect("filtered");
            if let Some(inst) = by_rid.get(rid) {
                let mut patch = gmap::to_google(&o.data, &g.user_tz)
                    .map_err(|e| caldav::Error::Unsupported(e.0))?;
                let obj = patch.as_object_mut().expect("object");
                obj.remove("recurrence");
                obj.insert("recurringEventId".into(), serde_json::json!(ev.id));
                if let Some(ost) = &inst.original_start_time {
                    obj.insert(
                        "originalStartTime".into(),
                        serde_json::to_value(ost).unwrap(),
                    );
                }
                g.client
                    .update_event(&cal_id, &inst.id, &patch, None)
                    .await?;
            }
        }
        for ex in &master.data.exdates {
            if let Some(inst) = by_rid.get(ex) {
                g.client.delete_event(&cal_id, &inst.id, None).await?;
            }
        }
    }
    let href = g.client.event_url(&cal_id, &ev.id);
    let etag = if series { None } else { ev.etag };
    Ok((href, etag))
}
