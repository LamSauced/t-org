<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Icon from "../components/Icon.svelte";
  import { api, type TaskInput } from "../lib/api";
  import { changes, fail, tz } from "../lib/state.svelte";
  import { fmtDate, todayIn } from "../lib/time";
  import type { Item } from "../lib/types";

  let tasks: Item[] = $state([]);
  let showDone = $state(false);
  let loading = $state(false);
  let quick = $state("");
  let quickDue = $state("");

  let editOpen = $state(false);
  let editing: Item | null = $state(null);
  let f = $state({ summary: "", due: "", dueTime: "", priority: 0, description: "", reminder: "" as number | "" });

  const today = $derived(todayIn(tz()));
  const done = (t: Item) => t.status === "COMPLETED" || !!t.completed;
  const dueDate = (t: Item) => t.due?.slice(0, 10) ?? null;

  const groups = $derived.by(() => {
    const open = tasks.filter((t) => !done(t));
    return [
      { name: "Overdue", items: open.filter((t) => dueDate(t) && dueDate(t)! < today), tone: "danger" },
      { name: "Today", items: open.filter((t) => dueDate(t) === today), tone: "accent" },
      { name: "Upcoming", items: open.filter((t) => dueDate(t) && dueDate(t)! > today), tone: "" },
      { name: "No date", items: open.filter((t) => !t.due), tone: "" },
      ...(showDone ? [{ name: "Completed", items: tasks.filter(done), tone: "" }] : []),
    ].filter((g) => g.items.length);
  });

  async function load() {
    loading = true;
    try {
      tasks = await api.tasks(showDone);
    } catch (e) {
      fail(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void showDone;
    void changes.tasks;
    load();
  });

  async function add(e: SubmitEvent) {
    e.preventDefault();
    if (!quick.trim()) return;
    try {
      await api.createTask({ summary: quick.trim(), due: quickDue || undefined });
      quick = "";
      quickDue = "";
      await load();
    } catch (err) {
      fail(err);
    }
  }

  async function toggle(t: Item) {
    try {
      await api.updateTask(t.id, { completed: !done(t) });
      await load();
    } catch (e) {
      fail(e);
    }
  }

  function edit(t: Item) {
    editing = t;
    const timed = t.due && t.due.length > 10;
    f = {
      summary: t.summary,
      due: t.due?.slice(0, 10) ?? "",
      dueTime: timed ? t.due!.slice(11, 16) : "",
      priority: t.priority ?? 0,
      description: t.description ?? "",
      reminder: t.alarms?.find((a) => a.minutes_before !== undefined)?.minutes_before ?? "",
    };
    editOpen = true;
  }

  async function save() {
    if (!editing) return;
    const body: TaskInput = {
      summary: f.summary,
      due: f.due ? (f.dueTime ? `${f.due}T${f.dueTime}` : f.due) : "",
      priority: f.priority,
      description: f.description,
      reminders: f.reminder === "" || !f.due ? [] : [{ minutes_before: f.reminder }],
    };
    try {
      await api.updateTask(editing.id, body);
      editOpen = false;
      await load();
    } catch (e) {
      fail(e);
    }
  }

  async function remove() {
    if (!editing || !confirm("Delete this task?")) return;
    try {
      await api.deleteTask(editing.id);
      editOpen = false;
      await load();
    } catch (e) {
      fail(e);
    }
  }

  function dueLabel(t: Item): string {
    if (!t.due) return "";
    const d = t.due.slice(0, 10);
    const day = d === today ? "Today" : fmtDate(d);
    // Timed due values are zoned; show the time as stored (wall clock).
    return t.due.length > 10 ? `${day} ${t.due.slice(11, 16)}` : day;
  }

  const PRIORITY: [number, string][] = [
    [0, "None"],
    [1, "High"],
    [5, "Medium"],
    [9, "Low"],
  ];
</script>

<div class="page">
  <div class="page-head">
    <h1>Tasks</h1>
    <span class="spacer"></span>
    <label class="check small"><input type="checkbox" bind:checked={showDone} /> Show completed</label>
  </div>

  <form class="add card" onsubmit={add}>
    <input bind:value={quick} placeholder="Add a task" aria-label="New task" />
    <input type="date" bind:value={quickDue} aria-label="Due date" />
    <button class="primary" type="submit" disabled={!quick.trim()}><Icon name="plus" size={16} />Add</button>
  </form>

  {#each groups as g (g.name)}
    <section>
      <h3 class={g.tone && `${g.tone}-head`}>{g.name} <span class="muted">{g.items.length}</span></h3>
      <ul class="tasks">
        {#each g.items as t (t.id)}
          <li class={[done(t) && "done"]}>
            <input type="checkbox" checked={done(t)} onchange={() => toggle(t)} aria-label={`Mark "${t.summary}" ${done(t) ? "not done" : "done"}`} />
            <button class="title" onclick={() => edit(t)}>
              <span>{t.summary}</span>
              {#if t.description}<span class="muted small desc">{t.description}</span>{/if}
            </button>
            {#if t.priority && t.priority <= 4}<span class="badge danger">!</span>{:else if t.priority === 5}<span class="badge warn">!</span>{/if}
            {#if t.due}<span class={["badge", dueDate(t)! < today && !done(t) ? "danger" : dueDate(t) === today ? "accent" : ""]}>{dueLabel(t)}</span>{/if}
          </li>
        {/each}
      </ul>
    </section>
  {:else}
    <div class="empty">{loading ? "Loading…" : "No tasks. Add one above, or ask in chat."}</div>
  {/each}
</div>

<Dialog bind:open={editOpen} title="Edit task">
  <form
    id="task-form"
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      save();
    }}
  >
    <label><span>Title</span><input bind:value={f.summary} required /></label>
    <div class="grid2">
      <label><span>Due date</span><input type="date" bind:value={f.due} /></label>
      <label><span>Time <span class="muted">(optional)</span></span><input type="time" bind:value={f.dueTime} disabled={!f.due} /></label>
    </div>
    <div class="grid2">
      <label>
        <span>Priority</span>
        <select bind:value={f.priority}>{#each PRIORITY as [v, l] (v)}<option value={v}>{l}</option>{/each}</select>
      </label>
      <label>
        <span>Reminder</span>
        <select bind:value={f.reminder} disabled={!f.due}>
          <option value="">None</option>
          <option value={0}>When due</option>
          <option value={60}>1 hour before</option>
          <option value={1440}>1 day before</option>
        </select>
      </label>
    </div>
    <label><span>Notes</span><textarea bind:value={f.description} rows="3"></textarea></label>
  </form>
  {#snippet footer()}
    <button class="danger" onclick={remove}>Delete</button>
    <span class="spacer"></span>
    <button onclick={() => (editOpen = false)}>Cancel</button>
    <button class="primary" type="submit" form="task-form">Save</button>
  {/snippet}
</Dialog>

<style>
  .add { display: flex; gap: 0.5rem; padding: 0.6rem; margin-bottom: 1.25rem; }
  .add input[type="date"] { width: 11rem; flex-shrink: 0; }
  section { margin-bottom: 1.25rem; }
  h3 { font-size: 0.85rem; text-transform: uppercase; letter-spacing: 0.02em; color: var(--muted); }
  .danger-head { color: var(--danger); }
  .accent-head { color: var(--accent); }
  .tasks { list-style: none; margin: 0; padding: 0; background: var(--surface); border: 1px solid var(--border); border-radius: var(--radius); }
  .tasks li { display: flex; align-items: center; gap: 0.6rem; padding: 0.55rem 0.75rem; border-bottom: 1px solid var(--border); }
  .tasks li:last-child { border-bottom: 0; }
  .tasks input[type="checkbox"] { width: 18px; height: 18px; flex-shrink: 0; }
  .title { all: unset; flex: 1; min-width: 0; cursor: pointer; display: flex; flex-direction: column; }
  .title span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .done .title > span:first-child { text-decoration: line-through; color: var(--muted); }
  @media (max-width: 600px) {
    .add { flex-wrap: wrap; }
    .add input:first-child { flex-basis: 100%; }
    .add input[type="date"] { flex: 1; width: auto; }
  }
</style>
