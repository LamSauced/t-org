<script lang="ts">
  import Tabs from "../components/Tabs.svelte";
  import { router } from "../lib/state.svelte";
  import Invites from "./admin/Invites.svelte";
  import Memory from "./admin/Memory.svelte";
  import Server from "./admin/Server.svelte";
  import Users from "./admin/Users.svelte";

  const tab = $derived(router.route.path.split("/")[2] ?? "users");
</script>

<div class="page">
  <h1>Admin</h1>
  <Tabs base="/admin" current={tab} tabs={[["users", "Users"], ["invites", "Invites"], ["memory", "Memory"], ["server", "Server"]]} />
  {#if tab === "invites"}<Invites />{:else if tab === "memory"}<Memory />{:else if tab === "server"}<Server />{:else}<Users />{/if}
</div>
