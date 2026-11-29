<script lang="ts">
  import { onMount } from "svelte";
  import { Badge } from "$lib/components/ui/badge";
  import { Button } from "$lib/components/ui/button";
  import * as api from "../api";
  import ConfirmDialog from "../components/ConfirmDialog.svelte";
  import ResponsiveRows from "../components/ResponsiveRows.svelte";
  import { formatMoney } from "../format";
  import { reportActionFailure, reportActionSuccess } from "../notifications";
  import type { Reseller } from "../types";

  // Resellers (ADR-0093): owner-kept records, archived but never deleted.
  const instanceId = $props.id();
  const formTitleId = `reseller-form-title-${instanceId}`;

  let resellers = $state<Reseller[]>([]);
  let loading = $state(true);
  let loadError = $state("");
  let showArchived = $state(false);

  // The create/edit form: `editing` is null when creating.
  let formOpen = $state(false);
  let editing = $state<Reseller | null>(null);
  let formName = $state("");
  let formNote = $state("");
  let formBusy = $state(false);

  let archiveTarget = $state<Reseller | null>(null);
  let archiveBusy = $state(false);

  // An archived Reseller that still owes stays listed without the toggle.
  const hidden = (r: Reseller) => r.archived_at !== null && r.uncollected_cents <= 0;
  const archivedCount = $derived(resellers.filter((r) => r.archived_at !== null).length);
  const shown = $derived(resellers.filter((r) => showArchived || !hidden(r)));

  async function load() {
    loading = true;
    try {
      resellers = await api.listResellers();
      loadError = "";
    } catch (caught) {
      loadError = caught instanceof Error ? caught.message : String(caught);
    } finally {
      loading = false;
    }
  }

  onMount(load);

  function openCreate() {
    editing = null;
    formName = "";
    formNote = "";
    formOpen = true;
  }

  function openEdit(reseller: Reseller) {
    editing = reseller;
    formName = reseller.name;
    formNote = reseller.note ?? "";
    formOpen = true;
  }

  function closeForm() {
    if (formBusy) return;
    formOpen = false;
  }

  async function submitForm(event: SubmitEvent) {
    event.preventDefault();
    formBusy = true;
    const input = { name: formName, note: formNote.trim() === "" ? null : formNote };
    try {
      const saved = editing
        ? await api.updateReseller(editing.id, input)
        : await api.createReseller(input);
      reportActionSuccess(editing ? "edit" : "create", `Reseller ${saved.name}`);
      formOpen = false;
      await load();
    } catch (caught) {
      reportActionFailure(editing ? "edit" : "create", "Reseller", caught);
    } finally {
      formBusy = false;
    }
  }

  async function confirmArchive() {
    if (!archiveTarget) return;
    archiveBusy = true;
    try {
      const archived = await api.archiveReseller(archiveTarget.id);
      reportActionSuccess("archive", `Reseller ${archived.name}`);
      archiveTarget = null;
      await load();
    } catch (caught) {
      reportActionFailure("archive", "Reseller", caught);
    } finally {
      archiveBusy = false;
    }
  }
</script>

<svelte:window
  onkeydown={(event) => {
    if (event.key === "Escape" && formOpen) {
      closeForm();
      event.preventDefault();
    }
  }}
/>

{#snippet actions(reseller: Reseller, size: "row" | "card")}
  {@const sizing = size === "card" ? "min-h-11 flex-1" : ""}
  <button
    class="rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent {sizing}"
    type="button"
    onclick={() => openEdit(reseller)}
  >
    Edit
  </button>
  {#if reseller.archived_at === null}
    <button
      class="rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent {sizing}"
      type="button"
      onclick={() => { archiveTarget = reseller; }}
    >
      Archive
    </button>
  {/if}
{/snippet}

<div class="space-y-6">
  <div class="flex items-center justify-between">
    <h2 class="text-2xl font-bold tracking-tight">Resellers</h2>
    <div class="flex items-center gap-2">
      <button class="rounded-md border bg-card px-3 py-1.5 text-sm hover:bg-accent max-md:hidden" type="button" onclick={load}>
        Refresh
      </button>
      <button
        class="rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground hover:bg-primary/90 max-md:whitespace-nowrap max-md:px-2.5 max-md:py-1 max-md:text-xs"
        type="button"
        onclick={openCreate}
      >
        Create Reseller
      </button>
    </div>
  </div>

  <div class="rounded-lg border bg-card">
    <div class="flex items-center justify-between gap-4 border-b px-4 py-3">
      <p class="text-sm text-muted-foreground">People you sell Voucher Batches to in bulk.</p>
      <label class="flex shrink-0 items-center gap-2 text-sm text-muted-foreground" for="show-archived-resellers">
        <input id="show-archived-resellers" type="checkbox" bind:checked={showArchived} />
        Show archived ({archivedCount})
      </label>
    </div>
    {#if loading && resellers.length === 0}
      <div class="p-4 text-center text-sm text-muted-foreground">Loading…</div>
    {:else if loadError}
      <div class="p-4 text-sm text-destructive">{loadError}</div>
    {:else if shown.length === 0}
      <div class="p-4 text-center text-sm text-muted-foreground">
        {resellers.length === 0 ? "No Resellers yet." : "No active Resellers."}
      </div>
    {:else}
      <div class="overflow-x-auto">
        <table class="w-full text-sm">
          <thead>
            <tr class="border-b text-left text-muted-foreground max-md:hidden">
              <th class="px-4 py-3 font-medium">Name</th>
              <th class="px-4 py-3 text-right font-medium">Sales</th>
              <th class="px-4 py-3 text-right font-medium">Owes</th>
              <th class="px-4 py-3 text-right font-medium">Actions</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            <ResponsiveRows rows={shown}>
              {#snippet row(r)}
                <tr class="hover:bg-muted/50">
                  <td class="px-4 py-3">
                    <div class="flex items-center gap-2 font-medium">
                      {r.name}
                      {#if r.archived_at !== null}<Badge variant="secondary">Archived</Badge>{/if}
                    </div>
                    {#if r.note}<div class="mt-1 text-xs text-muted-foreground">{r.note}</div>{/if}
                  </td>
                  <td class="px-4 py-3 text-right font-mono">{formatMoney(r.sales_cents)}</td>
                  <td class="px-4 py-3 text-right font-mono">{formatMoney(r.uncollected_cents)}</td>
                  <td class="px-4 py-3">
                    <div class="flex items-center justify-end gap-2">{@render actions(r, "row")}</div>
                  </td>
                </tr>
              {/snippet}
              {#snippet card(r)}
                <tr>
                  <td class="p-4">
                    <article>
                      <div class="flex items-start justify-between gap-3">
                        <div class="min-w-0">
                          <h4 class="break-all font-semibold">{r.name}</h4>
                          {#if r.note}<p class="mt-1 break-words text-xs text-muted-foreground">{r.note}</p>{/if}
                        </div>
                        {#if r.archived_at !== null}<Badge variant="secondary">Archived</Badge>{/if}
                      </div>
                      <dl class="mt-4 space-y-2">
                        <div class="flex items-start justify-between gap-4">
                          <dt class="shrink-0 text-xs text-muted-foreground">Sales</dt>
                          <dd class="min-w-0 flex-1 text-right font-mono">{formatMoney(r.sales_cents)}</dd>
                        </div>
                        <div class="flex items-start justify-between gap-4">
                          <dt class="shrink-0 text-xs text-muted-foreground">Owes</dt>
                          <dd class="min-w-0 flex-1 text-right font-mono font-medium">{formatMoney(r.uncollected_cents)}</dd>
                        </div>
                      </dl>
                      <div class="mt-4 flex w-full items-center gap-2">{@render actions(r, "card")}</div>
                    </article>
                  </td>
                </tr>
              {/snippet}
            </ResponsiveRows>
          </tbody>
        </table>
      </div>
    {/if}
  </div>
</div>

{#if formOpen}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4">
    <div
      class="w-full max-w-sm rounded-lg border bg-card p-6 shadow-lg"
      role="dialog"
      aria-modal="true"
      aria-labelledby={formTitleId}
      tabindex="-1"
    >
      <form onsubmit={submitForm}>
        <h3 class="mb-4 text-sm font-semibold" id={formTitleId}>
          {editing ? `Edit ${editing.name}` : "Create Reseller"}
        </h3>
        <div class="space-y-3">
          <label class="block text-sm">
            <span class="text-muted-foreground">Name</span>
            <input
              class="mt-1 w-full rounded-md border bg-background px-3 py-2 text-sm"
              maxlength="60"
              required
              bind:value={formName}
            />
          </label>
          <label class="block text-sm">
            <span class="text-muted-foreground">Note (optional)</span>
            <textarea
              class="mt-1 w-full rounded-md border bg-background px-3 py-2 text-sm"
              maxlength="200"
              rows="3"
              bind:value={formNote}
            ></textarea>
          </label>
        </div>
        <div class="mt-4 flex justify-end gap-2">
          <Button type="button" variant="outline" disabled={formBusy} onclick={closeForm}>Cancel</Button>
          <Button type="submit" disabled={formBusy || formName.trim() === ""}>
            {formBusy ? "Saving…" : editing ? "Save" : "Create"}
          </Button>
        </div>
      </form>
    </div>
  </div>
{/if}

{#if archiveTarget}
  <ConfirmDialog
    title={`Archive ${archiveTarget.name}?`}
    confirmLabel="Archive"
    busyLabel="Archiving…"
    busy={archiveBusy}
    onconfirm={confirmArchive}
    oncancel={() => { archiveTarget = null; }}
  >
    They will no longer be offered when you generate a Voucher Batch. Their
    record is kept, and an archived Reseller cannot be made active again.
  </ConfirmDialog>
{/if}
