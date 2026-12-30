// Launcher: choose where t-org runs, create the first account, then show the server's UI.
const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const show = (id, on = true) => ($(id).hidden = !on);
const switching = new URLSearchParams(location.search).has("switch");

function status(text) {
  $("status").textContent = text;
  show("status", !!text);
}
function error(text) {
  $("error").textContent = text || "";
  show("error", !!text);
}
async function busy(form, fn) {
  const btn = form.querySelector("button");
  btn.disabled = true;
  error("");
  try {
    await fn();
  } catch (e) {
    error(String(e));
    status("");
  } finally {
    btn.disabled = false;
  }
}

async function openApp() {
  status("Opening…");
  await invoke("open_app");
}

async function afterHostStarted(s) {
  if (s.needs_admin) {
    status("");
    show("choose", false);
    show("setup");
    $("username").focus();
  } else {
    await openApp();
  }
}

function render(s) {
  // Phones connect to a server; hosting is for computers.
  show("host-form", !s.mobile);
  if (s.mobile) document.querySelector("#choose h2").textContent = "Connect to your t-org server";
  show("autostart-row", !s.mobile);
  $("lan").checked = s.config.lan;
  $("commands").checked = s.config.allow_commands;
  // First start: keep the default (on); afterwards, what was chosen.
  if (s.config.mode) $("folders").checked = s.config.allow_folders;
  $("url").value = s.config.server_url || "";
  $("device-name").value = s.device_name || "";
  $("autostart").checked = s.autostart;
  $("where").textContent = s.data_dir ? `Data on this computer is kept in ${s.data_dir}` : "";
}

async function start() {
  let s = await invoke("get_state");
  render(s);
  const mode = s.config.mode;
  if (switching || !mode) {
    status("");
    show("choose");
    return;
  }
  try {
    if (mode === "host") {
      status("Starting t-org on this computer…");
      s = await invoke("start_host", { lan: s.config.lan, allowCommands: s.config.allow_commands, allowFolders: s.config.allow_folders });
      await afterHostStarted(s);
    } else if (mode === "paired") {
      status(`Connecting to ${s.paired_name || "your t-org"}…`);
      await invoke("connect_paired");
      await openApp();
    } else {
      status(`Connecting to ${s.config.server_url}…`);
      await invoke("connect", { url: s.config.server_url });
      await openApp();
    }
  } catch (e) {
    error(String(e));
    status("");
    show("choose");
  }
}

$("host-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  busy(ev.target, async () => {
    status("Starting t-org on this computer…");
    const s = await invoke("start_host", { lan: $("lan").checked, allowCommands: $("commands").checked, allowFolders: $("folders").checked });
    await afterHostStarted(s);
  });
});

window.__TAURI__.event.listen("pairing-waiting", () => {
  show("pair-waiting");
  status("Waiting for you to allow this device…");
});

$("pair-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  busy(ev.target, async () => {
    status("Pairing…");
    try {
      const name = await invoke("pair_server", { link: $("pair-link").value, deviceName: $("device-name").value });
      status(`Connecting to ${name}…`);
      await invoke("connect_paired");
      await openApp();
    } finally {
      show("pair-waiting", false);
    }
  });
});

$("remote-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  busy(ev.target, async () => {
    status("Connecting…");
    await invoke("connect", { url: $("url").value });
    await openApp();
  });
});

$("admin-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  busy(ev.target, async () => {
    await invoke("create_admin", { username: $("username").value.trim(), password: $("password").value });
    await openApp();
  });
});

$("autostart").addEventListener("change", async (ev) => {
  try {
    ev.target.checked = await invoke("set_autostart", { enabled: ev.target.checked });
  } catch (e) {
    error(String(e));
  }
});

start().catch((e) => {
  status("");
  error(String(e));
});
