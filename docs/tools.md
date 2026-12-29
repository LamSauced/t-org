# Tools, MCP servers and approvals

The assistant acts through tools: built-in ones (calendar, tasks, notes, time),
tools from MCP servers, and custom tools defined in settings.

## Asking first

Each tool has an **Ask first** switch (Settings → Tools). When it is on, the chat
pauses on that call and shows the tool and its exact arguments with **Allow**,
**Always allow** (allow and stop asking for this tool) and **Deny**. A denied call
does not run; the model is told the user declined. Unanswered requests expire
after 30 minutes. Pending requests survive a page reload, but not a server restart
(the reply ends and the call is recorded as interrupted).

Defaults:

| Tool | Asks first by default |
|---|---|
| Built-in reads and creates/updates | no |
| Built-in deletes (events, tasks, notes) | yes |
| MCP tools | yes, unless the server marks the tool read-only (`readOnlyHint`) |
| Custom web-request tools | GET: no; POST/PUT/PATCH/DELETE: yes |
| Shell tools | always (can't be turned off) |

`readOnlyHint` is the MCP server's own claim. Only add servers you trust, or turn
**Ask first** on for their tools.

Tools can also be switched off per user; the model never sees them.

## MCP servers

- **HTTP (streamable)**: any user can add one for themselves (unless an admin
  turns that off). Headers such as `Authorization: Bearer …` are stored encrypted.
  Admins can make one available to everyone.
- **Command (stdio)**: a program started on the server, available to everyone.
  Admins only, and only when the operator starts the server with
  `--allow-commands` (or `allow_commands = true` in the config file). The program
  runs as the server's user with a minimal environment (`PATH`, `HOME`, `LANG`,
  … plus the variables entered in settings).

Tools are named `<server>_<tool>`. A server is connected when added (one that
can't be reached isn't saved), kept connected, and reconnected after errors or
configuration changes; a failed server is retried after a minute or with the
reconnect button.

## Custom tools

**Web request** (any user): method, URL template and parameters. `{param}` in the
path or query is replaced by the URL-encoded value; the host can't contain
placeholders. Other parameters go in the query string (GET, DELETE) or a JSON
body (POST, PUT, PATCH). Secret headers are stored encrypted. Responses are capped
at 1 MB (32 KB is passed to the model).

**Shell** (admins, `--allow-commands`): a program and argument list, run without a
shell. Each `{param}` is substituted inside its own argument, so a value can't add
arguments or chain commands; values starting with `-` are refused. Output is
capped at 64 KB, with a timeout of 1-300 s.

The **Test** button runs a tool directly with arguments you enter.

## Network policy (Admin → Server)

URLs that regular users enter (personal model providers, CalDAV accounts, MCP
servers, web-request tools) may only reach public internet addresses by default.
Loopback, private (10/8, 172.16/12, 192.168/16, fc00::/7), link-local (including
cloud metadata at 169.254.169.254), CGNAT and similar ranges are refused, also
when a public name resolves to them (checked at every connection) and on
redirects. Environment proxies are ignored for these connections.

- **Let users connect to this server's local network**: turn on if users run
  their own CalDAV or model server at home.
- **Let users add their own MCP servers and web-request tools**: on by default.

Admins and anything set up by admins (shared providers, server-wide MCP servers
and tools, Google/Microsoft endpoints) are not restricted.
