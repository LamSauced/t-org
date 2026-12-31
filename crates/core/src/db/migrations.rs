//! Forward-only schema migrations tracked with `PRAGMA user_version`.

use rusqlite::Connection;

use crate::{Error, Result};

/// Append new migrations to the end; never edit or reorder shipped ones.
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_init.sql"),
    include_str!("migrations/0002_chat.sql"),
    include_str!("migrations/0003_organizer.sql"),
    include_str!("migrations/0004_sync.sql"),
    include_str!("migrations/0005_google.sql"),
    include_str!("migrations/0006_microsoft.sql"),
    include_str!("migrations/0007_tools.sql"),
    include_str!("migrations/0008_memory.sql"),
    include_str!("migrations/0009_push.sql"),
    include_str!("migrations/0010_email.sql"),
    include_str!("migrations/0011_files.sql"),
    include_str!("migrations/0012_workspace.sql"),
    include_str!("migrations/0013_vision_versions.sql"),
    include_str!("migrations/0014_remote.sql"),
    include_str!("migrations/0015_telegram.sql"),
];

pub(super) fn run(conn: &mut Connection) -> Result<()> {
    run_to(conn, MIGRATIONS.len())
}

fn run_to(conn: &mut Connection, target: usize) -> Result<()> {
    let target = target.min(MIGRATIONS.len());
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let current = usize::try_from(current).unwrap_or(0);
    if current > MIGRATIONS.len() {
        return Err(Error::Internal(anyhow::anyhow!(
            "database schema version {current} is newer than this build supports ({}); \
             upgrade t-org",
            MIGRATIONS.len()
        )));
    }
    if current >= target {
        return Ok(());
    }
    // SQLite's procedure for schema changes that rebuild tables: with foreign
    // keys enforced, dropping a table would cascade into its children. Turn
    // enforcement off (only possible outside a transaction), migrate, verify
    // integrity, then turn it back on.
    conn.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let result = (|| -> Result<()> {
        for (i, sql) in MIGRATIONS.iter().enumerate().take(target).skip(current) {
            let version = i + 1;
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            let violations: i64 =
                tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })?;
            if violations > 0 {
                return Err(Error::Internal(anyhow::anyhow!(
                    "migration {version} would leave {violations} broken foreign key references"
                )));
            }
            tx.execute_batch(&format!("PRAGMA user_version = {version}"))?;
            tx.commit()?;
            tracing::info!(version, "applied database migration");
        }
        Ok(())
    })();
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rebuild_keeps_child_rows() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        run_to(&mut c, 4).unwrap();
        c.execute_batch(
            "INSERT INTO users VALUES ('u1','lam','lam','x','user',0,0,0);
             INSERT INTO calendars (id, user_id, name, is_default, created_at, updated_at) VALUES ('c1','u1','Work',0,0,0);
             INSERT INTO sync_accounts (id, user_id, kind, name, base_url, created_at, updated_at) VALUES ('a1','u1','caldav','dav','http://x/',0,0);
             INSERT INTO sync_links (id, account_id, calendar_id, remote_url, mode) VALUES ('l1','a1','c1','http://x/c/','two_way');",
        )
        .unwrap();
        run(&mut c).unwrap();
        let links: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            links, 1,
            "rebuilding sync_accounts must not cascade into sync_links"
        );
        c.execute("INSERT INTO sync_accounts (id, user_id, kind, name, base_url, created_at, updated_at) VALUES ('a2','u1','google','g','http://g/',0,0)", []).unwrap();
        // Foreign keys are enforced again afterwards, including the rebuilt table.
        let fk: i64 = c
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        c.execute("DELETE FROM sync_accounts WHERE id = 'a1'", [])
            .unwrap();
        let links: i64 = c
            .query_row("SELECT COUNT(*) FROM sync_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(links, 0, "cascade still works on the rebuilt table");
    }
}
