<script lang="ts">
  import { untrack } from "svelte";
  import { api, type EventInput } from "../lib/api";
  import { fail, toast, tz } from "../lib/state.svelte";
  import { addDays, civilAdd, civilDiff, localInput, splitWhen } from "../lib/time";
  import type { Calendar, Item, Occurrence } from "../lib/types";
  import Dialog from "./Dialog.svelte";

  // Create a new event (`newOn` = date) or edit an existing occurrence.
  let {
    open = $bindable(false),
    occurrence = null,
    newOn = null,
    calendars,
    onsaved,
  }: {
    open?: boolean;
    occurrence?: Occurrence | null;
    newOn?: { date: string; hour?: number } | null;
    calendars: Calendar[];
    onsaved: () => void;
  } = $props();

  const REPEATS: [string, string][] = [
    ["", "Doesn't repeat"],
    ["FREQ=DAILY", "Every day"],
    ["FREQ=WEEKLY", "Every week"],
    ["FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR", "Every weekday"],
    ["FREQ=MONTHLY", "Every month"],
    ["FREQ=YEARLY", "Every year"],
    ["custom", "Custom (RRULE)…"],
  ];
  const REMINDERS: [number | "", string][] = [
    ["", "No reminder"],
    [0, "At start"],
    [5, "5 minutes before"],
    [10, "10 minutes before"],
    [15, "15 minutes before"],
    [30, "30 minutes before"],
    [60, "1 hour before"],
    [1440, "1 day before"],
  ];

  let item: Item | null = $state(null);
  let summary = $state("");
  let allDay = $state(false);
  let startLocal = $state(""); // datetime-local or date
  let endLocal = $state("");
  let location = $state("");
  let description = $state("");
  let repeat = $state("");
  let customRule = $state("");
  let reminder: number | "" = $state("");
  let calendarId = $state("");
  let scope: "one" | "all" = $state("one");
  let busy = $state(false);
  // False while the full event loads; the form is disabled so nothing typed is lost or misread.
  let ready = $state(false);
  let initial = "";

  const writable = $derived(calendars.filter((c) => !c.read_only));
  const readOnly = $derived(!!occurrence && calendars.find((c) => c.id === occurrence!.calendar_id)?.read_only === true);
  const recurring = $derived(!!occurrence?.recurring);
  const rule = $derived(repeat === "custom" ? customRule.trim() : repeat);

  function snapshot() {
    return JSON.stringify([summary, allDay, startLocal, endLocal, location, description, rule, reminder, calendarId]);
  }

  // Re-initialise only when the dialog opens (or its target changes) — not when
  // the fields that init() reads change, or typing would reset the form.
  $effect(() => {
    if (open) {
      void occurrence;
      void newOn;
      untrack(init);
    }
  });

  async function init() {
    ready = false;
    item = null;
    scope = "one";
    const zone = tz();
    if (occurrence) {
      summary = occurrence.summary;
      allDay = occurrence.all_day;
      if (allDay) {
        startLocal = occurrence.start.slice(0, 10);
        endLocal = occurrence.end ? addDays(occurrence.end.slice(0, 10), -1) : startLocal;
      } else {
        startLocal = localInput(occurrence.starts_at, zone);
        endLocal = occurrence.ends_at ? localInput(occurrence.ends_at, zone) : startLocal;
      }
      location = occurrence.location ?? "";
      calendarId = occurrence.calendar_id;
      try {
        item = await api.item(occurrence.event_id);
        description = item.description ?? "";
        const r = item.rrule ?? "";
        repeat = REPEATS.some(([v]) => v === r) ? r : "custom";
        customRule = repeat === "custom" ? r : "";
        reminder = item.alarms?.find((a) => a.minutes_before !== undefined)?.minutes_before ?? "";
      } catch (e) {
        fail(e);
      }
    } else {
      const date = newOn?.date ?? new Date().toISOString().slice(0, 10);
      const hour = newOn?.hour ?? 9;
      summary = "";
      allDay = false;
      startLocal = `${date}T${String(hour).padStart(2, "0")}:00`;
      endLocal = civilAdd(startLocal, 60);
      location = "";
      description = "";
      repeat = "";
      customRule = "";
      reminder = "";
      calendarId = (writable.find((c) => c.is_default) ?? writable[0])?.id ?? "";
    }
    initial = snapshot();
    ready = true;
  }

  function toggleAllDay() {
    if (allDay) {
      startLocal = startLocal.slice(0, 10);
      endLocal = (endLocal || startLocal).slice(0, 10);
    } else {
      startLocal = `${startLocal.slice(0, 10)}T09:00`;
      endLocal = `${startLocal.slice(0, 10)}T10:00`;
    }
  }

  /** Start/end fields for the API. All-day ends are exclusive on the server. */
  function times(): Pick<EventInput, "start" | "end"> {
    if (allDay) return { start: startLocal, end: addDays(endLocal || startLocal, 1) };
    return { start: startLocal, end: endLocal || undefined };
  }

  async function save() {
    if (!summary.trim()) return toast("Give the event a title", "error");
    busy = true;
    try {
      const reminders = reminder === "" ? [] : [{ minutes_before: reminder }];
      if (!occurrence) {
        await api.createEvent({ calendar_id: calendarId || undefined, summary, location, description, rrule: rule || undefined, reminders, ...times() });
      } else {
        const body: EventInput = { summary, location, description, reminders };
        const o = occurrence;
        // Only send times when they changed (so other fields can be edited without touching them).
        const timeChanged = initialTimes() !== currentTimes();
        if (recurring && scope === "one") {
          if (timeChanged) Object.assign(body, times());
          await api.updateEvent(o.event_id, body, o.occurrence);
        } else {
          if (timeChanged) Object.assign(body, seriesTimes());
          if ((item?.rrule ?? "") !== rule) body.rrule = rule;
          await api.updateEvent(o.event_id, body);
        }
      }
      open = false;
      onsaved();
    } catch (e) {
      fail(e);
    } finally {
      busy = false;
    }
  }

  const initialTimes = () => JSON.parse(initial).slice(1, 4).join("|");
  const currentTimes = () => [allDay, startLocal, endLocal].join("|");

  /**
   * New start/end for a whole series: shift the series' own start by however
   * much this occurrence was moved, so editing from a later occurrence doesn't
   * move the series start to that date.
   */
  function seriesTimes(): Pick<EventInput, "start" | "end" | "duration_minutes"> {
    if (!item?.start || !occurrence) return times();
    const [, wasAllDay, oldStart] = JSON.parse(initial) as [string, boolean, string];
    if (allDay !== wasAllDay) return times(); // kind changed: use as entered
    const { civil, zone } = splitWhen(item.start);
    if (allDay) {
      const shift = Math.round(civilDiff(oldStart, startLocal) / 1440);
      const start = addDays(civil.slice(0, 10), shift);
      const days = Math.max(0, Math.round(civilDiff(startLocal, endLocal || startLocal) / 1440));
      return { start, end: addDays(start, days + 1) };
    }
    const shifted = civilAdd(civil.slice(0, 16), civilDiff(oldStart, startLocal));
    const start = zone ? `${shifted}[${zone}]` : shifted;
    return { start, duration_minutes: Math.max(0, civilDiff(startLocal, endLocal || startLocal)) };
  }

  async function remove() {
    if (!occurrence) return;
    const one = recurring && scope === "one";
    if (!confirm(one ? "Delete this occurrence?" : recurring ? "Delete every occurrence of this event?" : "Delete this event?")) return;
    busy = true;
    try {
      await api.deleteEvent(occurrence.event_id, one ? occurrence.occurrence : undefined);
      open = false;
      onsaved();
    } catch (e) {
      fail(e);
    } finally {
      busy = false;
    }
  }
</script>

<Dialog bind:open title={occurrence ? (readOnly ? "Event" : "Edit event") : "New event"}>
  <form
    class="stack"
    id="event-form"
    onsubmit={(e) => {
      e.preventDefault();
      save();
    }}
  >
    <fieldset class="fields" disabled={!ready}>
    <label><span>Title</span><input bind:value={summary} disabled={readOnly} required /></label>
    <label class="check"><input type="checkbox" bind:checked={allDay} onchange={toggleAllDay} disabled={readOnly} /> All day</label>
    <div class="grid2">
      <label><span>Starts</span><input type={allDay ? "date" : "datetime-local"} bind:value={startLocal} disabled={readOnly} required /></label>
      <label><span>Ends</span><input type={allDay ? "date" : "datetime-local"} bind:value={endLocal} min={startLocal} disabled={readOnly} /></label>
    </div>
    <label><span>Location</span><input bind:value={location} disabled={readOnly} /></label>
    <div class="grid2">
      <label>
        <span>Repeats</span>
        <select bind:value={repeat} disabled={readOnly || (recurring && scope === "one")}>
          {#each REPEATS as [v, l] (v)}<option value={v}>{l}</option>{/each}
        </select>
      </label>
      <label>
        <span>Reminder</span>
        <select bind:value={reminder} disabled={readOnly}>
          {#each REMINDERS as [v, l] (v)}<option value={v}>{l}</option>{/each}
        </select>
      </label>
    </div>
    {#if repeat === "custom"}
      <label><span>Repeat rule</span><input bind:value={customRule} placeholder="FREQ=MONTHLY;BYDAY=2TU" disabled={readOnly} /></label>
    {/if}
    {#if !occurrence && writable.length > 1}
      <label>
        <span>Calendar</span>
        <select bind:value={calendarId}>{#each writable as c (c.id)}<option value={c.id}>{c.name}</option>{/each}</select>
      </label>
    {/if}
    <label><span>Notes</span><textarea bind:value={description} rows="3" disabled={readOnly}></textarea></label>
    {#if recurring && !readOnly}
      <fieldset class="scope">
        <legend>This is a repeating event. Apply changes to</legend>
        <label class="check"><input type="radio" bind:group={scope} value="one" /> Only this event</label>
        <label class="check"><input type="radio" bind:group={scope} value="all" /> All events in the series</label>
      </fieldset>
    {/if}
    {#if readOnly}<p class="muted small">This calendar is read-only.</p>{/if}
    </fieldset>
  </form>
  {#snippet footer()}
    {#if occurrence && !readOnly}<button class="danger" onclick={remove} disabled={busy}>Delete</button>{/if}
    <span class="spacer"></span>
    <button onclick={() => (open = false)}>{readOnly ? "Close" : "Cancel"}</button>
    {#if !readOnly}<button class="primary" type="submit" form="event-form" disabled={busy || !ready}>Save</button>{/if}
  {/snippet}
</Dialog>

<style>
  .fields { border: 0; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 0.75rem; min-width: 0; }
  .scope { border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 0.5rem 0.75rem; display: flex; flex-direction: column; gap: 0.35rem; }
  .scope legend { font-size: 0.85rem; color: var(--muted); padding: 0 0.25rem; }
</style>
