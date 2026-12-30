# Google Calendar sync — admin setup

> **Work in progress.** Built and tested against mocks only, not yet verified with the real service, so it's turned off: the app shows it as "coming soon". Start the server with `--experimental-oauth-sync` to try it.

t-org syncs Google calendars over Google's **CalDAV API** using OAuth 2.0
(authorization code + PKCE). Each server needs one OAuth client, registered once
by the admin. Users then connect their own Google accounts.

> Built and tested against a mock of Google's endpoints. Check each step
> against Google's current Cloud console before going live.

## 1. Google Cloud project

1. Create (or pick) a project in the Google Cloud console.
2. **APIs & Services → Library**: enable the **CalDAV API**.
3. **OAuth consent screen**: user type *External* (or *Internal* for a Workspace
   org). Add the scopes `openid`, `email` and
   `https://www.googleapis.com/auth/calendar`.
   - While the app is in **Testing** status only listed *test users* can sign in,
     and Google expires their refresh tokens after about 7 days, so users would
     have to reconnect weekly. Publish the app (calendar scopes may require
     Google's verification) for long-lived access.

## 2. OAuth client — pick the type that matches how users connect

| Client type | Redirect | Use when |
|---|---|---|
| **Web application** | `https://<public-url>/api/sync/oauth/callback` (Google requires HTTPS except for localhost) | The server has a public HTTPS URL; users connect from any browser, including phones. |
| **Desktop app** | loopback `http://127.0.0.1:<port>/…` (any port) | No public URL; users connect from the t-org desktop app (M7), which hands the code to the server. |

Google allows loopback redirects only for Desktop-type clients and exact,
pre-registered URIs for Web clients, so one client can't serve both flows.
Choose based on your deployment.

## 3. Configure t-org

```sh
t-org-server config public-url https://org.example.com      # Web client only
echo -n "$CLIENT_SECRET" | t-org-server config google --client-id "$CLIENT_ID" --client-secret-stdin
t-org-server config show     # prints the redirect URI to register with Google
```

Or via the admin API: `PUT /api/admin/server {"public_url": ...}` and
`PUT /api/admin/oauth/google {"client_id": ..., "client_secret": ...}`.
The client secret is encrypted at rest and never returned by the API.

## 4. How users connect

1. `POST /api/sync/oauth/google/start` → `{authorize_url, state, redirect_uri}`
   (desktop clients pass `{"redirect_uri": "http://127.0.0.1:<port>/cb"}`).
2. The user approves access at `authorize_url`.
3. Google redirects to the callback: either this server's
   `/api/sync/oauth/callback` (Web client), or the desktop app's loopback
   listener, which then calls `POST /api/sync/oauth/google/finish {state, code}`.
4. The new account lists the user's calendars; link them with
   `POST /api/sync/accounts/{id}/links` as with any CalDAV account.

Security properties: PKCE (S256); `state` is random, single-use, bound to the user
who started, and expires after 10 minutes; redirect URIs are limited to this
server's callback or loopback addresses; tokens are encrypted at rest; access
tokens are refreshed shortly before expiry. If the user revokes access in their
Google account, the account shows `needs_auth` until they connect again (which
repairs the same account and keeps its calendar links).

## Endpoint overrides

`PUT /api/admin/oauth/google` also accepts `auth_url`, `token_url`,
`caldav_principal` and `caldav_primary` (`{email}` placeholder). They default to
Google's endpoints and exist for testing (the test suite points them at a mock).
