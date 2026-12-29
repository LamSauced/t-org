<script lang="ts">
  import Icon from "./components/Icon.svelte";
  import Toasts from "./components/Toasts.svelte";
  import { loadSession, navigate, router, session, signOut } from "./lib/state.svelte";
  import Admin from "./views/Admin.svelte";
  import CalendarView from "./views/Calendar.svelte";
  import Chat from "./views/Chat.svelte";
  import Login from "./views/Login.svelte";
  import Notes from "./views/Notes.svelte";
  import Settings from "./views/Settings.svelte";
  import Tasks from "./views/Tasks.svelte";

  $effect(() => {
    loadSession();
  });

  const nav = $derived([
    { path: "/chat", label: "Chat", icon: "chat" },
    { path: "/calendar", label: "Calendar", icon: "calendar" },
    { path: "/tasks", label: "Tasks", icon: "tasks" },
    { path: "/notes", label: "Notes", icon: "notes" },
    { path: "/settings", label: "Settings", icon: "settings" },
    ...(session.user?.role === "admin" ? [{ path: "/admin", label: "Admin", icon: "shield" }] : []),
  ]);

  const section = $derived("/" + (router.route.path.split("/")[1] ?? ""));

  // Signed in on the login/register route → go to chat.
  $effect(() => {
    if (session.user && (section === "/" || section === "/register")) navigate("/chat");
  });
</script>

{#if !session.ready}
  <div class="boot" aria-busy="true"></div>
{:else if !session.user}
  <Login />
{:else}
  <div class="shell">
    <nav aria-label="Main">
      <div class="brand"><span class="logo" aria-hidden="true"></span><span>t-org</span></div>
      {#each nav as item (item.path)}
        <a href={"#" + item.path} class={[section === item.path && "active"]} aria-current={section === item.path ? "page" : undefined}>
          <Icon name={item.icon} /><span>{item.label}</span>
        </a>
      {/each}
      <div class="spacer"></div>
      <div class="me">
        <span class="small">{session.user.display_name}</span>
        <button class="ghost icon" onclick={signOut} title="Sign out" aria-label="Sign out"><Icon name="logout" size={18} /></button>
      </div>
    </nav>
    <main>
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
<Toasts />

<style>
  .boot { height: 100%; }
  .shell { display: grid; grid-template-columns: var(--nav-w) 1fr; height: 100%; }
  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0.75rem;
    border-right: 1px solid var(--border);
    background: var(--surface);
  }
  .brand { display: flex; align-items: center; gap: 0.5rem; font-weight: 700; padding: 0.4rem 0.6rem 0.9rem; }
  .logo { width: 20px; height: 20px; border-radius: 6px; background: var(--accent); }
  nav a {
    display: flex;
    align-items: center;
    gap: 0.65rem;
    padding: 0.5rem 0.65rem;
    border-radius: var(--radius-sm);
    color: var(--text);
    text-decoration: none;
  }
  nav a:hover { background: var(--surface-2); }
  nav a.active { background: var(--accent-soft); color: var(--accent); font-weight: 600; }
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
    .brand, .spacer, .me { display: none; }
    nav a { flex-direction: column; gap: 2px; font-size: 0.7rem; padding: 0.35rem 0.25rem; flex: 1; }
    main { grid-row: 1; }
  }
</style>
