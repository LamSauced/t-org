<script lang="ts">
  import Icon from "./components/Icon.svelte";
  import RemoteIndicator from "./components/RemoteIndicator.svelte";
  import SearchModal from "./components/SearchModal.svelte";
  import { forgetServer, pendingPairing, remote, reconnect } from "./lib/remoteState.svelte";
  import { API_VERSION, REMOTE_APP } from "./lib/version";
  import Connect from "./views/Connect.svelte";
  import Toasts from "./components/Toasts.svelte";
  import { loadSession, navigate, router, session, signOut } from "./lib/state.svelte";
  import Admin from "./views/Admin.svelte";
  import CalendarView from "./views/Calendar.svelte";
  import Chat from "./views/Chat.svelte";
  import Login from "./views/Login.svelte";
  import Notes from "./views/Notes.svelte";
  import Settings from "./views/Settings.svelte";
  import Tasks from "./views/Tasks.svelte";

  let searchOpen = $state(false);

  $effect(() => {
    loadSession();
  });

  function onGlobalKey(e: KeyboardEvent) {
    if (!session.user) return;
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      searchOpen = true;
    }
  }

  const nav = $derived([
    { path: "/chat", label: "Chat", icon: "chat" },
    { path: "/calendar", label: "Calendar", icon: "calendar" },
    { path: "/tasks", label: "Tasks", icon: "tasks" },
    { path: "/notes", label: "Notes", icon: "notes" },
    { path: "/settings", label: "Settings", icon: "settings" },
    ...(session.user?.role === "admin" ? [{ path: "/admin", label: "Admin", icon: "shield" }] : []),
  ]);

  const section = $derived("/" + (router.route.path.split("/")[1] ?? ""));

  // Signed in on the login/register route → go to chat (unless a pairing link is waiting).
  $effect(() => {
    if (session.user && (section === "/" || section === "/register" || (section === "/connect" && pendingPairing() === null))) navigate("/chat");
  });

  async function retry() {
    session.ready = false;
    await reconnect();
    await loadSession();
  }

  function forget() {
    if (!confirm(`Forget ${remote.name || "this server"} on this device? You'll need to pair it again to connect.`)) return;
    forgetServer();
    navigate("/connect");
  }

  const versionNote = $derived(
    session.serverApi === null || session.serverApi === API_VERSION
      ? ""
      : session.serverApi < API_VERSION
        ? "Your t-org server is older than this app. Update the server to use everything here."
        : "This app is older than your t-org server. Reload the page to update it.",
  );
</script>

<svelte:window onkeydown={onGlobalKey} />

{#if (REMOTE_APP && !remote.paired) || (section === "/connect" && (!session.user || pendingPairing() !== null))}
  <Connect />
{:else if !session.ready}
  <div class="boot" aria-busy="true"></div>
{:else if !session.user && session.unreachable}
  <div class="unreachable">
    <div class="card stack">
      <h1>Can't reach {remote.name || "your t-org server"}</h1>
      <p class="small">{remote.error || "Check that the computer running t-org is on and online, then try again."}</p>
      <div class="row wrap">
        <button class="primary" onclick={retry}>Try again</button>
        {#if remote.paired}<button class="ghost" onclick={forget}>Forget this server</button>{/if}
      </div>
    </div>
  </div>
{:else if !session.user}
  <Login />
  {#if remote.paired}<div class="login-remote"><RemoteIndicator /></div>{/if}
{:else}
  <div class="shell">
    <nav aria-label="Main">
      <div class="brand"><span class="logo" aria-hidden="true"></span><span>t-org</span></div>
      {#each nav as item (item.path)}
        <a href={"#" + item.path} class={[section === item.path && "active"]} aria-current={section === item.path ? "page" : undefined}>
          <Icon name={item.icon} /><span>{item.label}</span>
        </a>
      {/each}
      <button type="button" class="nav-search" onclick={() => (searchOpen = true)} title="Search everything (Ctrl+K)" aria-label="Search everything">
        <Icon name="search" /><span>Search</span><kbd class="kbd">⌘K</kbd>
      </button>
      <div class="spacer"></div>
      <RemoteIndicator />
      <div class="me">
        <span class="small">{session.user.display_name}</span>
        <button class="ghost icon" onclick={signOut} title="Sign out" aria-label="Sign out"><Icon name="logout" size={18} /></button>
      </div>
    </nav>
    <main>
      <RemoteIndicator banner />
      {#if versionNote}<div class="version-note small" role="status">{versionNote}</div>{/if}
      {#if section === "/calendar"}
        <CalendarView />
      {:else if section === "/tasks"}
        <Tasks />
      {:else if section === "/notes"}
        <Notes />
      {:else if section === "/settings"}
        <Settings />
      {:else if section === "/admin" && session.user.role === "admin"}
        <Admin />
      {:else}
        <Chat />
      {/if}
    </main>
  </div>
{/if}
<SearchModal bind:open={searchOpen} />
<Toasts />

<style>
  .boot { height: 100%; }
  .unreachable { min-height: 100%; display: grid; place-items: center; padding: 1rem; }
  .unreachable .card { width: min(420px, 100%); }
  .unreachable h1 { font-size: 1.2rem; margin: 0; }
  .login-remote { position: fixed; bottom: calc(0.75rem + env(safe-area-inset-bottom)); left: 50%; transform: translateX(-50%); }
  .version-note { padding: 0.5rem 1rem; background: var(--accent-soft); border-bottom: 1px solid var(--border); }
  .shell { display: grid; grid-template-columns: var(--nav-w) 1fr; height: 100%; }
  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0.75rem;
    border-right: 1px solid var(--border);
    background: var(--surface);
  }
  .brand { display: flex; align-items: center; gap: 0.5rem; font-weight: 700; padding: 0.4rem 0.6rem 0.9rem; letter-spacing: 0.03em; }
  .logo { width: 20px; height: 20px; border-radius: var(--radius-sm); background: var(--accent); flex: none; }
  :global(html[data-tui="1"]) .brand { font-family: var(--mono); text-transform: uppercase; letter-spacing: 0.08em; }
  :global(html[data-tui="1"]) .logo { width: 10px; height: 18px; border-radius: 0; }
  nav a {
    display: flex;
    align-items: center;
    gap: 0.65rem;
    padding: 0.45rem 0.65rem;
    border-radius: var(--radius-sm);
    border-left: 2px solid transparent;
    color: var(--text);
    text-decoration: none;
  }
  nav a:hover { background: var(--surface-2); }
  nav a.active { background: var(--accent-soft); color: var(--accent); font-weight: 600; border-left-color: var(--accent); }
  :global(html[data-tui="1"]) nav a.active::after { content: "<"; margin-left: auto; font-weight: 700; opacity: 0.85; }
  .nav-search {
    display: flex;
    align-items: center;
    gap: 0.65rem;
    padding: 0.45rem 0.65rem;
    border: 0;
    border-left: 2px solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--muted);
    text-align: left;
    font: inherit;
    cursor: pointer;
  }
  .nav-search:hover { background: var(--surface-2); color: var(--text); }
  .nav-search span { flex: 1; }
  .kbd { font-size: 0.7rem; padding: 0.1rem 0.35rem; border: 1px solid var(--border); border-radius: var(--radius-sm); color: var(--muted); font-family: var(--mono); }
  .me { display: flex; align-items: center; gap: 0.25rem; padding: 0.25rem 0 0 0.6rem; border-top: 1px solid var(--border); padding-top: 0.5rem; }
  .me span { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  main { min-width: 0; height: 100%; overflow-y: auto; }

  /* Phones: bottom tab bar. */
  @media (max-width: 899px) {
    .shell { grid-template-columns: 1fr; grid-template-rows: 1fr auto; }
    nav {
      grid-row: 2;
      flex-direction: row;
      justify-content: space-around;
      padding: 0.25rem 0.25rem calc(0.25rem + env(safe-area-inset-bottom));
      border-right: 0;
      border-top: 1px solid var(--border);
    }
    .brand, .spacer, .me, nav :global(.indicator), .kbd { display: none; }
    nav a, .nav-search { flex-direction: column; gap: 2px; font-size: 0.7rem; padding: 0.35rem 0.25rem; flex: 1; align-items: center; border-left: 0; border-top: 2px solid transparent; }
    nav a.active { border-left: 0; border-top-color: var(--accent); }
    :global(html[data-tui="1"]) nav a.active::after { display: none; }
    .nav-search span { flex: none; }
    main { grid-row: 1; }
  }
</style>
