<script lang="ts">
  import Tabs from "../components/Tabs.svelte";
  import { router } from "../lib/state.svelte";
  import Appearance from "./settings/Appearance.svelte";
  import Assistant from "./settings/Assistant.svelte";
  import Devices from "./settings/Devices.svelte";
  import Email from "./settings/Email.svelte";
  import Files from "./settings/Files.svelte";
  import Models from "./settings/Models.svelte";
  import Profile from "./settings/Profile.svelte";
  import Sync from "./settings/Sync.svelte";
  import Tools from "./settings/Tools.svelte";

  const tab = $derived(router.route.path.split("/")[2] ?? "profile");
</script>

<div class="page">
  <h1>Settings</h1>
  <Tabs
    base="/settings"
    current={tab}
    tabs={[
      ["profile", "Profile"],
      ["appearance", "Appearance"],
      ["assistant", "Assistant"],
      ["models", "Models"],
      ["tools", "Tools"],
      ["email", "Email"],
      ["files", "Files"],
      ["sync", "Sync"],
      ["devices", "Devices"],
    ]}
  />
  {#if tab === "appearance"}<Appearance />
  {:else if tab === "assistant"}<Assistant />
  {:else if tab === "models"}<Models />
  {:else if tab === "tools"}<Tools />
  {:else if tab === "email"}<Email />
  {:else if tab === "files"}<Files />
  {:else if tab === "sync"}<Sync />
  {:else if tab === "devices"}<Devices />
  {:else}<Profile />{/if}
</div>
