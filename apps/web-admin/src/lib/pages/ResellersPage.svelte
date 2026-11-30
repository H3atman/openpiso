<script lang="ts">
  import { onMount } from "svelte";
  import { toast } from "svelte-sonner";
  import { Badge } from "$lib/components/ui/badge";
  import { Button } from "$lib/components/ui/button";
  import * as api from "../api";
  import ConfirmDialog from "../components/ConfirmDialog.svelte";
  import ResponsiveRows from "../components/ResponsiveRows.svelte";
  import { formatCentsAsPesosInput, formatDate, formatMoney, parsePesosToCents } from "../format";
  import { reportActionFailure, reportActionSuccess } from "../notifications";
  import type { Reseller, ResellerCollection } from "../types";

  // Resellers (ADR-0093): owner-kept records, archived but never deleted.
  const instanceId = $props.id();
  const formTitleId = `reseller-form-title-${instanceId}`;
  const payTitleId = `reseller-pay-title-${instanceId}`;
  const historyTitleId = `reseller-history-title-${instanceId}`;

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

  // Record payment (a Reseller Collection): the amount starts at everything
  // owed and may be lowered; a confirm step precedes the permanent record.
  let payTarget = $state<Reseller | null>(null);
  let payAmount = $state("");
  let payNote = $state("");
  let payConfirming = $state(false);
  let payBusy = $state(false);
  const payCents = $derived(parsePesosToCents(payAmount));
  const payValid = $derived(
    payTarget !== null && payCents !== null && payCents > 0 && payCents <= payTarget.uncollected_cents,
  );

  // One Reseller's past collections, newest first.
  let historyTarget = $state<Reseller | null>(null);
  let history = $state<ResellerCollection[] | null>(null);
  let historyError = $state("");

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

  function openPayment(reseller: Reseller) {
    payTarget = reseller;
    payAmount = formatCentsAsPesosInput(reseller.uncollected_cents);
    payNote = "";
    payConfirming = false;
  }

  function closePayment() {
    if (payBusy) return;
    payTarget = null;
  }

  function continuePayment(event: SubmitEvent) {
    event.preventDefault();
    if (payValid) payConfirming = true;
  }

  async function recordPayment() {
    if (!payTarget || payCents === null) return;
    payBusy = true;
    const name = payTarget.name;
    try {
      const recorded = await api.recordResellerPayment(
        payTarget.id,
        payCents,
        payNote.trim() === "" ? null : payNote,
      );
      toast.success(`Recorded ${formatMoney(recorded.amount_cents)} from ${name}`);
      payTarget = null;
    } catch (caught) {
      reportActionFailure("collect", name, caught);
      payConfirming = false;
    } finally {
      payBusy = false;
    }
    await load();
    // A refused payment keeps the dialog open: show what is owed now.
    const open = payTarget;
    if (open) payTarget = resellers.find((r) => r.id === open.id) ?? null;
  }

  async function openHistory(reseller: Reseller) {
    historyTarget = reseller;
    history = null;
    historyError = "";
    // Drop a reply that lands after the dialog closed or moved to another
    // Reseller, success or failure alike.
    const current = () => historyTarget?.id === reseller.id;
    try {
      const rows = await api.listResellerCollections(reseller.id);
      if (current()) history = rows;
    } catch (caught) {
      if (current()) historyError = caught instanceof Error ? caught.message : String(caught);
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
    if (event.key !== "Escape") return;
    if (formOpen) closeForm();
    else if (payTarget) closePayment();
    else if (historyTarget) historyTarget = null;
    else return;
    event.preventDefault();
  }}
/>

{#snippet actions(reseller: Reseller, size: "row" | "card")}
  {@const sizing = size === "card" ? "min-h-11" : ""}
  <button
    class="whitespace-nowrap rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent disabled:opacity-50 {sizing}"
    type="button"
    aria-label="Record payment from {reseller.name}"
    disabled={reseller.uncollected_cents <= 0}
    onclick={() => openPayment(reseller)}
  >
    Record payment
  </button>
  <button
    class="whitespace-nowrap rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent {sizing}"
    type="button"
    aria-label="Collections from {reseller.name}"
    onclick={() => openHistory(reseller)}
  >
    Payments
  </button>
  <button
    class="whitespace-nowrap rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent {sizing}"
    type="button"
    onclick={() => openEdit(reseller)}
  >
    Edit
  </button>
  {#if reseller.archived_at === null}
    <button
      class="whitespace-nowrap rounded-md border bg-card px-2.5 py-1 text-xs hover:bg-accent {sizing}"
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
              <th class="px-4 py-3 text-right font-medium">Collected</th>
              <th class="px-4 py-3 text-right font-medium">Owes</th>
              <th class="px-4 py-3 text-right font-medium">Actions</th>
            </tr>
          </thead>
          <tbody class="divide-y">
            <ResponsiveRows rows={shown}>
              {#snippet row(r)}
                <tr class="hover:bg-muted/50">
                  <td class="px-4 py-3">
                    <div class="flex items-center gap-2 break-all font-medium">
                      {r.name}
                      {#if r.archived_at !== null}<Badge variant="secondary">Archived</Badge>{/if}
                    </div>
                    {#if r.note}<div class="mt-1 break-words text-xs text-muted-foreground">{r.note}</div>{/if}
                  </td>
                  <td class="px-4 py-3 text-right font-mono">{formatMoney(r.sales_cents)}</td>
                  <td class="px-4 py-3 text-right font-mono">{formatMoney(r.collected_cents)}</td>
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
                          <dt class="shrink-0 text-xs text-muted-foreground">Collected</dt>
                          <dd class="min-w-0 flex-1 text-right font-mono">{formatMoney(r.collected_cents)}</dd>
                        </div>
                        <div class="flex items-start justify-between gap-4">
                          <dt class="shrink-0 text-xs text-muted-foreground">Owes</dt>
                          <dd class="min-w-0 flex-1 text-right font-mono font-medium">{formatMoney(r.uncollected_cents)}</dd>
                        </div>
                      </dl>
                      <div class="mt-4 grid w-full grid-cols-2 gap-2">{@render actions(r, "card")}</div>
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

{#if payTarget}
  {@const owed = payTarget.uncollected_cents}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4">
    <div
      class="w-full max-w-sm rounded-lg border bg-card p-6 shadow-lg"
      role="dialog"
      aria-modal="true"
      aria-labelledby={payTitleId}
      tabindex="-1"
    >
      {#if !payConfirming}
        <form onsubmit={continuePayment}>
          <h3 class="text-sm font-semibold" id={payTitleId}>Record payment</h3>
          <p class="mt-1 text-sm text-muted-foreground">{payTarget.name} · Owes {formatMoney(owed)}</p>
          <div class="mt-4 space-y-3">
            <label class="block text-sm">
              <span class="text-muted-foreground">Amount (₱)</span>
              <input
                class="mt-1 w-full rounded-md border bg-background px-3 py-2 text-sm"
                inputmode="decimal"
                required
                bind:value={payAmount}
              />
            </label>
            {#if payAmount.trim() !== "" && !payValid}
              <p class="text-xs text-destructive">Enter an amount above ₱0.00 and at most {formatMoney(owed)}.</p>
            {/if}
            <label class="block text-sm">
              <span class="text-muted-foreground">Note (optional)</span>
              <textarea
                class="mt-1 w-full rounded-md border bg-background px-3 py-2 text-sm"
                maxlength="200"
                rows="2"
                placeholder="e.g. 1st payment, paid via GCash"
                bind:value={payNote}
              ></textarea>
            </label>
          </div>
          <div class="mt-4 flex justify-end gap-2">
            <Button type="button" variant="outline" onclick={closePayment}>Cancel</Button>
            <Button id="record-payment-continue" type="submit" disabled={!payValid}>Continue</Button>
          </div>
        </form>
      {:else if payCents !== null}
        <h3 class="text-sm font-semibold" id={payTitleId}>
          Record {formatMoney(payCents)} from {payTarget.name}?
        </h3>
        <div class="mt-2 space-y-2 text-sm text-muted-foreground">
          <p>{formatMoney(owed - payCents)} will remain owed.</p>
          {#if payNote.trim() !== ""}<p>Note: {payNote.trim()}</p>{/if}
          <p>
            A recorded payment cannot be undone or edited. If you record too little, record another
            payment. It does not change any sales figure.
          </p>
        </div>
        <div class="mt-4 flex justify-end gap-2">
          <Button type="button" variant="outline" disabled={payBusy} onclick={() => (payConfirming = false)}>Back</Button>
          <Button id="record-payment-confirm" type="button" disabled={payBusy} onclick={recordPayment}>
            {payBusy ? "Recording…" : "Record payment"}
          </Button>
        </div>
      {/if}
    </div>
  </div>
{/if}

{#if historyTarget}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4" onclick={() => (historyTarget = null)}>
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="max-h-[calc(100dvh-2rem)] w-full max-w-md overflow-y-auto rounded-lg border bg-card p-6 shadow-lg"
      role="dialog"
      aria-modal="true"
      aria-labelledby={historyTitleId}
      tabindex="-1"
      onclick={(event) => event.stopPropagation()}
    >
      <h3 class="text-sm font-semibold" id={historyTitleId}>Payments from {historyTarget.name}</h3>
      <p class="mt-1 text-sm text-muted-foreground">
        Collected {formatMoney(historyTarget.collected_cents)} · Owes {formatMoney(historyTarget.uncollected_cents)}
      </p>
      {#if historyError}
        <p class="mt-4 text-sm text-destructive">{historyError}</p>
      {:else if history === null}
        <p class="mt-4 text-sm text-muted-foreground">Loading…</p>
      {:else if history.length === 0}
        <p class="mt-4 text-sm text-muted-foreground">No payments recorded yet.</p>
      {:else}
        <ul class="mt-4 divide-y rounded-md border">
          {#each history as payment (payment.id)}
            <li class="px-3 py-2 text-sm">
              <div class="flex items-baseline justify-between gap-4">
                <span class="text-muted-foreground">{formatDate(payment.collected_at)}</span>
                <span class="font-mono">{formatMoney(payment.amount_cents)}</span>
              </div>
              {#if payment.note}<p class="mt-1 break-words text-xs text-muted-foreground">{payment.note}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
      <div class="mt-4 flex justify-end">
        <Button type="button" variant="outline" onclick={() => (historyTarget = null)}>Close</Button>
      </div>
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
