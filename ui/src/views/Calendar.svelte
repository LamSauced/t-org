<script lang="ts">
  import { apiFetch } from "../lib/transport";
  import Dialog from "../components/Dialog.svelte";
  import EventEditor from "../components/EventEditor.svelte";
  import Icon from "../components/Icon.svelte";
  import { api, auth } from "../lib/api";
  import { changes, fail, toast, tz } from "../lib/state.svelte";
  import { addDays, addMonths, fmtDate, fmtTime, parseYmd, partsIn, startOfWeek, todayIn, ymd, type YMD } from "../lib/time";
  import type { Calendar, Occurrence } from "../lib/types";

  type View = "month" | "week" | "agenda";
  const narrow = window.matchMedia("(max-width: 899px)").matches;

  let view: View = $state((localStorage.getItem("t-org.calview") as View) || (narrow ? "agenda" : "month"));
  let anchor: YMD = $state(todayIn(tz()));
  let calendars: Calendar[] = $state([]);
  let hidden: string[] = $state(JSON.parse(localStorage.getItem("t-org.hiddenCals") ?? "[]"));
  let events: Occurrence[] = $state([]);
  let loading = $state(false);

  let editorOpen = $state(false);
  let editing: Occurrence | null = $state(null);
  let newOn: { date: string; hour?: number } | null = $state(null);
  let manageOpen = $state(false);

  const today = $derived(todayIn(tz()));
  const range = $derived.by((): [YMD, YMD] => {
    if (view === "month") {
      const first = ymd(parseYmd(anchor).y, parseYmd(anchor).m, 1);
      const start = startOfWeek(first);
      return [start, addDays(start, 41)];
    }
    if (view === "week") {
      const start = startOfWeek(anchor);
      return [start, addDays(start, 6)];
    }
    return [anchor, addDays(anchor, 29)];
  });
  const days = $derived.by(() => {
    const n = Math.round((Date.parse(range[1]) - Date.parse(range[0])) / 86400000) + 1;
    return Array.from({ length: n }, (_, i) => addDays(range[0], i));
  });
  const colorOf = $derived(new Map(calendars.map((c) => [c.id, c.color ?? "var(--accent)"])));
  const shown = $derived(events.filter((e) => !hidden.includes(e.calendar_id)));

  /** Events touching each day (in the user's zone). */
  const byDay = $derived.by(() => {
    const map = new Map<YMD, Occurrence[]>();
    const zone = tz();
    for (const e of shown) {
      let first: YMD;
      let last: YMD;
      if (e.all_day) {
        first = e.start.slice(0, 10);
        last = e.end ? addDays(e.end.slice(0, 10), -1) : first;
      } else {
        first = partsIn(e.starts_at, zone).date;
        // An event ending exactly at midnight doesn't touch the next day.
        const end = e.ends_at ? new Date(new Date(e.ends_at).getTime() - 1).toISOString() : e.starts_at;
        last = partsIn(end, zone).date;
        if (last < first) last = first;
      }
      for (let d = first, n = 0; d <= last && n < 62; d = addDays(d, 1), n++) {
        if (!map.has(d)) map.set(d, []);
        map.get(d)!.push(e);
      }
    }
    for (const list of map.values()) list.sort((a, b) => Number(b.all_day) - Number(a.all_day) || a.starts_at.localeCompare(b.starts_at));
    return map;
  });

  const title = $derived.by(() => {
    const { y, m } = parseYmd(anchor);
    if (view === "month") return new Intl.DateTimeFormat(undefined, { month: "long", year: "numeric", timeZone: "UTC" }).format(new Date(Date.UTC(y, m - 1, 1)));
    if (view === "week") return `${fmtDate(range[0], { month: "short", day: "numeric" })} – ${fmtDate(range[1], { month: "short", day: "numeric", year: "numeric" })}`;
    return "Upcoming";
  });

  async function load() {
    loading = true;
    try {
      [calendars, events] = await Promise.all([api.calendars(), api.events(range[0], range[1])]);
    } catch (e) {
      fail(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void range;
    void changes.calendar;
    load();
  });
  $effect(() => localStorage.setItem("t-org.calview", view));
  $effect(() => localStorage.setItem("t-org.hiddenCals", JSON.stringify(hidden)));

  function step(dir: number) {
    if (view === "month") anchor = addMonths(anchor, dir);
    else anchor = addDays(anchor, dir * (view === "week" ? 7 : 30));
  }

  function openEvent(e: Occurrence) {
    editing = e;
    newOn = null;
    editorOpen = true;
  }

  function create(date: YMD, hour?: number) {
    editing = null;
    newOn = { date, hour };
    editorOpen = true;
  }

  function label(e: Occurrence): string {
    return e.all_day ? e.summary : `${fmtTime(e.starts_at, tz())} ${e.summary}`;
  }

  // ---- week view layout
  const hourFmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", timeZone: "UTC" });
  const hourLabel = (h: number) => hourFmt.format(new Date(Date.UTC(2026, 0, 1, h)));
  const HOUR_PX = 48;
  let weekScroller: HTMLElement | undefined = $state();
  $effect(() => {
    if (view === "week" && weekScroller) weekScroller.scrollTop = 7 * HOUR_PX;
  });

  /** Timed events of a day with vertical position and side-by-side columns for overlaps. */
  function timed(day: YMD) {
    const zone = tz();
    const list = (byDay.get(day) ?? []).filter((e) => !e.all_day);
    const placed = list.map((e) => {
      const s = partsIn(e.starts_at, zone);
      const startMin = s.date < day ? 0 : s.hour * 60 + s.minute;
      let endMin = 24 * 60;
      if (e.ends_at) {
        const en = partsIn(e.ends_at, zone);
        if (en.date === day) endMin = en.hour * 60 + en.minute;
      }
      return { e, startMin, endMin: Math.max(endMin, startMin + 26), col: 0, cols: 1 };
    });
    // Greedy column assignment within clusters of overlapping events.
    placed.sort((a, b) => a.startMin - b.startMin);
    let cluster: typeof placed = [];
    let clusterEnd = -1;
    const flush = () => {
      const cols = Math.max(1, ...cluster.map((p) => p.col + 1));
      for (const p of cluster) p.cols = cols;
      cluster = [];
    };
    for (const p of placed) {
      if (p.startMin >= clusterEnd) flush();
      const used = new Set(cluster.filter((c) => c.endMin > p.startMin).map((c) => c.col));
      while (used.has(p.col)) p.col++;
      cluster.push(p);
      clusterEnd = Math.max(clusterEnd, p.endMin);
    }
    flush();
    return placed;
  }

  // ---- calendar management
  let newCalName = $state("");

  async function addCalendar() {
    if (!newCalName.trim()) return;
    try {
      await api.createCalendar(newCalName.trim());
      newCalName = "";
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function setColor(c: Calendar, color: string) {
    try {
      await api.updateCalendar(c.id, { color });
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function renameCal(c: Calendar) {
    const name = prompt("Calendar name", c.name);
    if (!name?.trim()) return;
    try {
      await api.updateCalendar(c.id, { name });
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function deleteCal(c: Calendar) {
    if (!confirm(`Delete "${c.name}" and all its events?`)) return;
    try {
      await api.deleteCalendar(c.id);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function importIcs(c: Calendar, input: HTMLInputElement) {
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    try {
      const r = await api.importIcs(c.id, await file.text());
      toast(`Imported ${r.created} new, ${r.updated} updated${r.skipped.length ? `, ${r.skipped.length} skipped` : ""}`);
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function exportIcs(c: Calendar) {
    try {
      const resp = await apiFetch(api.exportIcsUrl(c.id), { headers: { Authorization: `Bearer ${auth.token}` } });
      if (!resp.ok) throw new Error(`Export failed (${resp.status})`);
      const url = URL.createObjectURL(await resp.blob());
      const a = document.createElement("a");
      a.href = url;
      a.download = `${c.name.replace(/[^\w.-]+/g, "_") || "calendar"}.ics`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (e) {
      fail(e);
    }
  }

  const weekdayNames = $derived(Array.from({ length: 7 }, (_, i) => fmtDate(addDays(startOfWeek(today), i), { weekday: "short" })));
</script>

<div class="cal">
  <header>
    <div class="nav">
      <button class="ghost icon" onclick={() => step(-1)} aria-label="Previous"><Icon name="left" /></button>
      <button class="small" onclick={() => (anchor = today)}>Today</button>
      <button class="ghost icon" onclick={() => step(1)} aria-label="Next"><Icon name="right" /></button>
    </div>
    <h1>{title}</h1>
    <div class="spacer"></div>
    <div class="seg" role="group" aria-label="View">
      {#each ["month", "week", "agenda"] as v (v)}
        <button class={["small", view === v && "on"]} aria-pressed={view === v} onclick={() => (view = v as View)}>{v[0]!.toUpperCase() + v.slice(1)}</button>
      {/each}
    </div>
    <button class="small" onclick={() => (manageOpen = true)}>Calendars</button>
    <button class="primary small" onclick={() => create(view === "agenda" ? today : anchor)}><Icon name="plus" size={16} />Event</button>
  </header>

  {#if view === "month"}
    <div class="month" aria-busy={loading}>
      {#each weekdayNames as w (w)}<div class="wd">{w}</div>{/each}
      {#each days as d (d)}
        <div
          class={["day", d.slice(0, 7) !== anchor.slice(0, 7) && "other", d === today && "today"]}
          role="button"
          tabindex="0"
          aria-label={fmtDate(d, { weekday: "long", month: "long", day: "numeric" })}
          onclick={(e) => {
            if (e.target === e.currentTarget) create(d);
          }}
          onkeydown={(e) => {
            if (e.key === "Enter" && e.target === e.currentTarget) create(d);
          }}
        >
          <span class="num">{parseYmd(d).d}</span>
          {#each (byDay.get(d) ?? []).slice(0, 3) as e (e.event_id + (e.occurrence ?? ""))}
            <button class={["chip", e.all_day && "allday"]} style:--c={colorOf.get(e.calendar_id)} onclick={() => openEvent(e)} title={label(e)}>{label(e)}</button>
          {/each}
          {#if (byDay.get(d)?.length ?? 0) > 3}
            <button class="more" onclick={() => ((anchor = d), (view = "agenda"))}>+{byDay.get(d)!.length - 3} more</button>
          {/if}
        </div>
      {/each}
    </div>
  {:else if view === "week"}
    <div class="week">
      <div class="week-head">
        <div class="gutter"></div>
        {#each days as d (d)}
          <div class={["wh", d === today && "today"]}>
            <span>{fmtDate(d, { weekday: "short" })}</span> <strong>{parseYmd(d).d}</strong>
            <div class="alldays">
              {#each (byDay.get(d) ?? []).filter((e) => e.all_day) as e (e.event_id + (e.occurrence ?? ""))}
                <button class="chip allday" style:--c={colorOf.get(e.calendar_id)} onclick={() => openEvent(e)}>{e.summary}</button>
              {/each}
            </div>
          </div>
        {/each}
      </div>
      <div class="week-body" bind:this={weekScroller}>
        <div class="hours">
          {#each Array.from({ length: 24 }, (_, h) => h) as h (h)}<div class="hour" style:height="{HOUR_PX}px">{h ? hourLabel(h) : ""}</div>{/each}
        </div>
        {#each days as d (d)}
          <div
            class={["col", d === today && "today"]}
            style:height="{24 * HOUR_PX}px"
            role="button"
            tabindex="-1"
            aria-label={`New event on ${d}`}
            onclick={(ev) => {
              if (ev.target === ev.currentTarget) create(d, Math.floor(ev.offsetY / HOUR_PX));
            }}
            onkeydown={() => {}}
          >
            {#each timed(d) as p (p.e.event_id + (p.e.occurrence ?? ""))}
              <button
                class="block"
                style:--c={colorOf.get(p.e.calendar_id)}
                style:top="{(p.startMin / 60) * HOUR_PX}px"
                style:height="{((p.endMin - p.startMin) / 60) * HOUR_PX - 2}px"
                style:left="{(p.col / p.cols) * 100}%"
                style:width="calc({100 / p.cols}% - 3px)"
                onclick={() => openEvent(p.e)}
              >
                <strong>{p.e.summary}</strong>
                <span>{fmtTime(p.e.starts_at, tz())}{p.e.location ? ` · ${p.e.location}` : ""}</span>
              </button>
            {/each}
          </div>
        {/each}
      </div>
    </div>
  {:else}
    <div class="agenda page">
      {#each days.filter((d) => byDay.has(d)) as d (d)}
        <section>
          <h3 class={[d === today && "today"]}>{d === today ? "Today · " : ""}{fmtDate(d, { weekday: "long", month: "long", day: "numeric" })}</h3>
          {#each byDay.get(d) ?? [] as e (e.event_id + (e.occurrence ?? ""))}
            <button class="row-ev" onclick={() => openEvent(e)}>
              <span class="dot" style:--c={colorOf.get(e.calendar_id)}></span>
              <span class="when">{e.all_day ? "All day" : fmtTime(e.starts_at, tz())}</span>
              <span class="what"><strong>{e.summary}</strong>{#if e.location}<span class="muted sep">· {e.location}</span>{/if}</span>
              {#if e.recurring}<Icon name="refresh" size={14} label="Repeats" />{/if}
            </button>
          {/each}
        </section>
      {:else}
        <div class="empty">{loading ? "Loading…" : "Nothing scheduled in the next 30 days."}</div>
      {/each}
    </div>
  {/if}
</div>

<EventEditor bind:open={editorOpen} occurrence={editing} {newOn} {calendars} onsaved={load} />

<Dialog bind:open={manageOpen} title="Calendars" wide>
  <ul class="list">
    {#each calendars as c (c.id)}
      <li class="row wrap">
        <label class="check">
          <input
            type="checkbox"
            checked={!hidden.includes(c.id)}
            onchange={(e) => (hidden = e.currentTarget.checked ? hidden.filter((h) => h !== c.id) : [...hidden, c.id])}
          />
          <span class="sr-only">Show {c.name}</span>
        </label>
        <input type="color" value={c.color ?? "#2f6fde"} onchange={(e) => setColor(c, e.currentTarget.value)} aria-label={`Color of ${c.name}`} />
        <strong class="spacer">{c.name}</strong>
        {#if c.is_default}<span class="badge accent">default</span>{/if}
        {#if c.read_only}<span class="badge">read-only</span>{/if}
        <label class="btn small" title="Import .ics">
          <Icon name="upload" size={15} />Import
          <input type="file" accept=".ics,text/calendar" class="sr-only" onchange={(e) => importIcs(c, e.currentTarget)} disabled={c.read_only} />
        </label>
        <button class="small" onclick={() => exportIcs(c)}><Icon name="download" size={15} />Export</button>
        <button class="small ghost icon" onclick={() => renameCal(c)} aria-label={`Rename ${c.name}`}><Icon name="edit" size={16} /></button>
        <button class="small ghost icon danger" onclick={() => deleteCal(c)} aria-label={`Delete ${c.name}`}><Icon name="trash" size={16} /></button>
      </li>
    {/each}
  </ul>
  <form
    class="row"
    onsubmit={(e) => {
      e.preventDefault();
      addCalendar();
    }}
  >
    <input bind:value={newCalName} placeholder="New calendar name" aria-label="New calendar name" />
    <button class="primary" type="submit">Add</button>
  </form>
  <p class="muted small">Synced calendars are managed in <a href="#/settings/sync" onclick={() => (manageOpen = false)}>Settings → Sync</a>.</p>
</Dialog>

<style>
  .cal { display: flex; flex-direction: column; height: 100%; }
  header { display: flex; align-items: center; gap: 0.5rem; padding: 0.6rem 1rem; border-bottom: 1px solid var(--border); flex-wrap: wrap; }
  header h1 { margin: 0; font-size: 1.15rem; }
  .nav { display: flex; align-items: center; gap: 0.15rem; }
  .seg { display: inline-flex; border: 1px solid var(--border); border-radius: var(--radius-sm); overflow: hidden; }
  .seg button { border: 0; border-radius: 0; }
  .seg button.on { background: var(--accent-soft); color: var(--accent); }

  .month { flex: 1; display: grid; grid-template-columns: repeat(7, 1fr); grid-template-rows: auto repeat(6, 1fr); min-height: 0; overflow: auto; }
  .wd { padding: 0.35rem 0.5rem; font-size: 0.78rem; color: var(--muted); border-bottom: 1px solid var(--border); text-transform: uppercase; }
  .day {
    border-right: 1px solid var(--border);
    border-bottom: 1px solid var(--border);
    padding: 0.25rem;
    min-height: 92px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    cursor: pointer;
  }
  .day:nth-child(7n + 7) { border-right: 0; }
  .day.other { background: color-mix(in srgb, var(--surface-2) 50%, transparent); }
  .day.other .num { color: var(--muted); }
  .num { font-size: 0.8rem; padding: 0.1rem 0.3rem; align-self: flex-start; border-radius: var(--radius-pill); pointer-events: none; }
  .day.today .num { background: var(--accent); color: var(--accent-fg); }
  .chip {
    all: unset;
    font-size: 0.78rem;
    padding: 0.05rem 0.35rem;
    border-radius: var(--radius-sm);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: pointer;
    border-left: 3px solid var(--c);
    background: color-mix(in srgb, var(--c) 10%, transparent);
  }
  .chip.allday { background: var(--c); color: #fff; border-left: 0; }
  .chip:hover { filter: brightness(0.95); }
  .more { all: unset; font-size: 0.75rem; color: var(--muted); padding: 0 0.35rem; cursor: pointer; }

  .week { flex: 1; display: flex; flex-direction: column; min-height: 0; }
  .week-head { display: grid; grid-template-columns: 52px repeat(7, 1fr); border-bottom: 1px solid var(--border); }
  .wh { padding: 0.35rem; font-size: 0.85rem; text-align: center; min-width: 0; }
  .wh.today strong { color: var(--accent); }
  .alldays { display: flex; flex-direction: column; gap: 2px; margin-top: 0.25rem; text-align: left; }
  .week-body { flex: 1; overflow-y: auto; display: grid; grid-template-columns: 52px repeat(7, 1fr); }
  .hour { font-size: 0.72rem; color: var(--muted); text-align: right; padding-right: 0.4rem; transform: translateY(-0.5em); }
  .col {
    position: relative;
    border-left: 1px solid var(--border);
    background-image: linear-gradient(var(--border) 1px, transparent 1px);
    background-size: 100% 48px;
  }
  .col.today { background-color: color-mix(in srgb, var(--accent) 4%, transparent); }
  .block {
    all: unset;
    position: absolute;
    box-sizing: border-box;
    padding: 0.1rem 0.35rem;
    border-radius: var(--radius-sm);
    font-size: 0.75rem;
    line-height: 1.25;
    overflow: hidden;
    cursor: pointer;
    background: color-mix(in srgb, var(--c) 18%, var(--surface));
    border-left: 3px solid var(--c);
    display: flex;
    flex-direction: column;
  }
  /* Children must not shrink: with overflow:hidden a flex item can collapse to 0 height. */
  .block > * { flex-shrink: 0; }
  .block strong { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .block span { color: var(--muted); }

  .agenda section { margin-bottom: 1.25rem; }
  .agenda h3 { font-size: 0.85rem; color: var(--muted); text-transform: uppercase; letter-spacing: 0.02em; }
  .agenda h3.today { color: var(--accent); }
  .row-ev {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: 0.75rem;
    width: 100%;
    padding: 0.6rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    margin-bottom: 0.35rem;
    cursor: pointer;
  }
  .row-ev:hover { background: var(--surface-2); }
  .dot { width: 10px; height: 10px; border-radius: var(--radius-pill); background: var(--c); flex-shrink: 0; }
  .when { width: 5.5rem; flex-shrink: 0; color: var(--muted); font-size: 0.88rem; }
  .sep { margin-left: 0.35em; }
  .what { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  @media (max-width: 899px) {
    header h1 { order: -1; width: 100%; }
    .day { min-height: 64px; }
    .chip { font-size: 0.68rem; }
    .week-head, .week-body { grid-template-columns: 36px repeat(7, minmax(0, 1fr)); }
    .block span { display: none; }
  }
</style>
