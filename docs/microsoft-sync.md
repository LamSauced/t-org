# Outlook / Microsoft 365 sync — admin setup

> **Work in progress.** Built and tested against mocks only, not yet verified with the real service, so it's turned off: the app shows it as "coming soon". Start the server with `--experimental-oauth-sync` to try it.

Microsoft has no CalDAV, so t-org syncs Outlook calendars through the
**Microsoft Graph** API (v1.0) with OAuth 2.0 (authorization code + PKCE).
Each server needs one app registration, made once by the admin.

> Built and tested against an in-memory mock of the Microsoft token endpoint and
> Graph. Check each step against the current Entra admin center before going live.

## 1. App registration (Microsoft Entra admin center → App registrations)

1. **New registration.** Supported account types:
   - *Accounts in any organizational directory and personal Microsoft accounts* → tenant `common` (default)
   - work/school only → `organizations`; personal only → `consumers`; a single org → its tenant id
2. **Redirect URI**, matching how users connect:

   | Platform | Redirect URI | Use when |
   |---|---|---|
   | **Web** | `https://<public-url>/api/sync/oauth/callback` | The server has a public HTTPS URL (browser sign-in from any device). Needs a client secret. |
   | **Mobile and desktop applications** | `http://localhost` (Microsoft allows any port on loopback) | No public URL; users connect from the desktop app (M7). Public client, no secret. |

3. **API permissions → Microsoft Graph → Delegated:** `Calendars.ReadWrite`,
   `offline_access`, `openid`, `email`. Work/school tenants may require admin
   consent.
4. For a Web registration: **Certificates & secrets → New client secret** (note
   its expiry; sync stops when it expires).

## 2. Configure t-org

```sh
t-org-server config public-url https://org.example.com     # Web platform only
echo -n "$SECRET" | t-org-server config microsoft --client-id "$APP_ID" --tenant common --client-secret-stdin
t-org-server config show
```

Or `PUT /api/admin/oauth/microsoft {"client_id", "client_secret", "tenant"}`.
The secret is encrypted at rest and never returned.

## 3. How users connect

Same as Google: `POST /api/sync/oauth/microsoft/start` → approve → the
callback (or `POST /api/sync/oauth/microsoft/finish` from the desktop app) →
the account lists the user's calendars; link them with
`POST /api/sync/accounts/{id}/links`. Calendars the user can't edit (shared,
holidays) are linked pull-only.

## What syncs

- Events, including recurring series (Outlook patterns ↔ RRULE), edited and
  cancelled occurrences, all-day events, location, plain-text body,
  categories, and one reminder (Outlook supports one per event).
- Times keep their original time zone (Windows names are mapped via CLDR).

## Known limits

- **No delta queries yet:** each sync lists the calendar's events and, for
  recurring series, their occurrences. Fine for personal calendars; large
  calendars cost more requests.
- **Occurrence edits are tracked from 180 days ago to 2 years ahead.** Older
  edited/cancelled occurrences show as in the original series.
- **Repeat rules Outlook can't express** (e.g. "1st and 15th of the month",
  hourly) stay local and are reported in the sync result; `RDATE` likewise.
- **Tasks** are not synced (Microsoft To Do is a separate API).
- **Attendees** are not mapped; on push t-org only PATCHes the fields it
  manages, so attendees set in Outlook are left untouched there.
- Microsoft **rotates refresh tokens** on every refresh; t-org saves each new
  one. If a refresh fails (revoked consent, expired secret), the account shows
  `needs_auth` until the user reconnects.

## Endpoint overrides

`auth_url`, `token_url` and `graph_url` default to Microsoft's (derived from the
tenant) and exist for testing; the test suite points them at the mock.
