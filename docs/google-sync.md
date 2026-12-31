# Google Calendar sync — admin setup

t-org syncs Google calendars over the **Google Calendar REST API v3** using
OAuth 2.0 (authorization code + PKCE). Each server needs one OAuth client,
registered once by the admin. Users then connect their own Google accounts and
choose which calendars (primary, secondary, or read-only shared) to sync.

Google Calendar sync is **enabled by default** on both `t-org-server` and
`t-org-desktop`.

## 1. Google Cloud project

1. Create (or pick) a project in the [Google Cloud console](https://console.cloud.google.com/).
2. **APIs & Services → Library**: search for **Google Calendar API** and click **Enable**.
3. **Google Auth Platform / OAuth consent screen**:
   - Choose *External* (or *Internal* for a Google Workspace organization).
   - Add the scopes: `openid`, `email`, and `https://www.googleapis.com/auth/calendar`.
   - While the app is in **Testing** mode, add your Google email under **Test users**.
     *(Note: Google expires refresh tokens after ~7 days while in Testing mode. Publish the app for long-lived access.)*

## 2. Create an OAuth 2.0 client ID

Under **APIs & Services → Credentials → Create Credentials → OAuth client ID**, choose **Web application** and register the **Authorized redirect URI** shown under **Admin → Server → Google Calendar sync** in t-org:

- **Desktop app (`t-org-desktop` hosting locally):** `http://127.0.0.1:7700/api/sync/oauth/callback` (use the exact port shown in Admin → Server if different).
- **Self-hosted server with a public URL:** `https://<public-url>/api/sync/oauth/callback`.

Copy the generated **Client ID** and **Client secret**.

## 3. Configure t-org

Open **Admin → Server → Google Calendar sync**, paste the **Client ID** and
**Client secret**, and click **Save**.

Or via the CLI:

```sh
t-org-server config public-url https://org.example.com      # public server only
echo -n "$CLIENT_SECRET" | t-org-server config google --client-id "$CLIENT_ID" --client-secret-stdin
t-org-server config show     # prints the redirect URI to register with Google
```

The client secret is encrypted at rest and never returned by the API.

## 4. Connect your account

1. Open **Settings → Sync** (directly on the server or desktop app; OAuth callbacks are disabled over remote access tunnels) and click **Connect Google**.
2. Approve access in your browser.
3. Choose which calendars to link (**Sync** for two-way or **Read-only** for pull-only).

## Sync features & security

- Discovers all calendars in `calendarList` (primary, secondary, shared, colors, read/write role).
- Syncs single events, all-day events, recurring series (`RRULE` + `EXDATE`), edited/cancelled occurrence exceptions, locations, descriptions, and reminders.
- Uses incremental `syncToken` polling with automatic full resync on HTTP `410 Gone`.
- Uses PKCE (S256), random single-use `state` bound to the initiating user (10-minute expiry), encrypted token storage, automatic token refresh before expiry (and once on HTTP `401`), and clean reconnect without duplicating accounts.
- If you revoke access in your Google account, the account shows `sign in again` until you reconnect.

## Endpoint overrides (testing)

`PUT /api/admin/oauth/google` also accepts `auth_url`, `token_url`, and `api_url`
(default: `https://www.googleapis.com/calendar/v3`) for testing against a mock server.
