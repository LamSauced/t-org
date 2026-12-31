<script lang="ts">
  import jsQR from "jsqr";
  import { clearSession, navigate } from "../lib/state.svelte";
  import { parsePairing, type PairingPayload } from "../lib/pairing.ts";
  import { pairViaRelays, remoteConfig, saveRemote } from "../lib/remote/remote.ts";
  import { clearPendingPairing, pendingPairing, watchRemote } from "../lib/remoteState.svelte";

  let payload = $state<PairingPayload | null>(pendingPairing());
  let link = $state("");
  let deviceName = $state(defaultDeviceName());
  let step = $state<"start" | "pairing" | "waiting" | "error">("start");
  let error = $state("");
  let scanning = $state(false);
  let video: HTMLVideoElement | undefined = $state();
  let stream: MediaStream | null = null;
  const current = remoteConfig();

  function defaultDeviceName(): string {
    const ua = navigator.userAgent;
    const device = /iPhone/.test(ua)
      ? "iPhone"
      : /iPad/.test(ua)
        ? "iPad"
        : /Android/.test(ua)
          ? "Android phone"
          : /Mac/.test(ua)
            ? "Mac"
            : /Windows/.test(ua)
              ? "Windows PC"
              : "Computer";
    const browser = /Edg\//.test(ua) ? "Edge" : /Firefox\//.test(ua) ? "Firefox" : /Chrome\//.test(ua) ? "Chrome" : /Safari\//.test(ua) ? "Safari" : "";
    return browser ? `${device} (${browser})` : device;
  }

  function useLink(text: string) {
    try {
      payload = parsePairing(text);
      error = "";
      step = "start";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      step = "error";
    }
  }

  async function scan() {
    error = "";
    try {
      stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" } });
    } catch {
      error = "Couldn't open the camera. Allow camera access, or paste the link instead.";
      step = "error";
      return;
    }
    scanning = true;
    await Promise.resolve();
    if (!video) return;
    video.srcObject = stream;
    await video.play().catch(() => {});
    const detector =
      "BarcodeDetector" in window
        ? new (window as unknown as { BarcodeDetector: new (o: object) => { detect: (v: HTMLVideoElement) => Promise<{ rawValue: string }[]> } }).BarcodeDetector({ formats: ["qr_code"] })
        : null;
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    const tick = async () => {
      if (!scanning || !video) return;
      let text: string | null = null;
      if (video.readyState >= 2) {
        if (detector) {
          text = (await detector.detect(video).catch(() => []))[0]?.rawValue ?? null;
        } else if (ctx) {
          canvas.width = video.videoWidth;
          canvas.height = video.videoHeight;
          ctx.drawImage(video, 0, 0);
          text = jsQR(ctx.getImageData(0, 0, canvas.width, canvas.height).data, canvas.width, canvas.height)?.data ?? null;
        }
      }
      if (text && /pair=/.test(text)) {
        stopScan();
        useLink(text);
        return;
      }
      requestAnimationFrame(() => void tick());
    };
    void tick();
  }

  function stopScan() {
    scanning = false;
    stream?.getTracks().forEach((t) => t.stop());
    stream = null;
  }

  $effect(() => () => stopScan());

  async function connect() {
    if (!payload) return;
    step = "pairing";
    error = "";
    try {
      const cfg = await pairViaRelays(payload, deviceName.trim() || defaultDeviceName(), () => (step = "waiting"));
      clearSession();
      saveRemote(cfg);
      clearPendingPairing();
      watchRemote();
      navigate("/");
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      step = "error";
    }
  }

  function startOver() {
    payload = null;
    clearPendingPairing();
    step = "start";
    error = "";
  }
</script>

<div class="connect">
  <div class="card stack box">
    <div class="brand"><span class="logo" aria-hidden="true"></span><h1>Connect to your t-org</h1></div>

    {#if payload}
      <p>Pair this device with <strong>{payload.n}</strong>.</p>
      {#if current && current.server !== payload.s}
        <p class="small muted">This replaces the connection to {current.name} on this device.</p>
      {/if}
      {#if step === "waiting"}
        <div class="waiting stack" role="status">
          <strong>Almost there</strong>
          <span>Allow "{deviceName}" on a device that's signed in to t-org (it shows a notice), then come back here.</span>
        </div>
      {:else}
        <label><span>Name for this device</span><input bind:value={deviceName} maxlength="60" disabled={step === "pairing"} /></label>
        <button class="primary" onclick={connect} disabled={step === "pairing"}>{step === "pairing" ? "Connecting…" : "Connect"}</button>
      {/if}
      {#if step === "error"}<p class="error" role="alert">{error}</p>{/if}
      {#if step !== "pairing" && step !== "waiting"}<button class="link small" onclick={startOver}>Use a different code</button>{/if}
    {:else}
      <p class="small">
        On a device that's signed in to t-org, open <strong>Settings → Devices → Pair a device</strong>. Then scan the code with this device, or paste
        the link here.
      </p>
      {#if scanning}
        <!-- svelte-ignore a11y_media_has_caption -->
        <video bind:this={video} playsinline muted class="viewfinder" aria-label="Camera"></video>
        <button onclick={stopScan}>Stop scanning</button>
      {:else}
        <button class="primary" onclick={scan}>Scan the QR code</button>
      {/if}
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          useLink(link);
        }}
      >
        <input class="spacer" bind:value={link} placeholder="…or paste the pairing link" aria-label="Pairing link" autocapitalize="none" spellcheck="false" />
        <button type="submit" disabled={!link.trim()}>Continue</button>
      </form>
      {#if step === "error"}<p class="error" role="alert">{error}</p>{/if}
      <p class="small muted">The connection is end-to-end encrypted. Only devices you pair can reach your t-org.</p>
    {/if}
  </div>
</div>

<style>
  .connect { min-height: 100%; display: grid; place-items: center; padding: 1rem; }
  .box { width: min(440px, 100%); }
  .brand { display: flex; align-items: center; gap: 0.6rem; }
  .brand h1 { font-size: 1.25rem; margin: 0; }
  .logo { width: 22px; height: 22px; border-radius: var(--radius-sm); background: var(--accent); }
  .viewfinder { width: 100%; border-radius: var(--radius-sm); background: #000; aspect-ratio: 1; object-fit: cover; }
  .waiting { padding: 0.75rem; border: 1px solid var(--accent); border-radius: var(--radius-sm); gap: 0.3rem; }
  .error { color: var(--danger); margin: 0; }
  button.link { background: none; border: none; padding: 0; color: var(--accent); cursor: pointer; align-self: flex-start; }
</style>
