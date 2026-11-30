<script lang="ts">
  // Screen Monitoring (ADR-0094): one tile per visible PC, in a grid that
  // never rearranges. One socket carries the Screen Frames of every tile on
  // screen as `[id length: u8][PC id][JPEG]`; the page reports its tiles on
  // screen up the same socket, and the Admin captures only those PCs. A
  // hidden tab reports none, which ends watching until it is shown again.
  // Selecting a tile enlarges it: the grid is hidden, the page reports that
  // PC as `enlarged`, and its Client captures at the enlarged tier (about
  // 10 fps, 1280 px) until the owner goes back to the grid.
  // Watching lasts while this page is mounted.
  import ArrowLeftIcon from "@lucide/svelte/icons/arrow-left";
  import { onMount } from "svelte";
  import { Button } from "$lib/components/ui/button";
  import { getScreenTiles } from "$lib/api";
  import { screenTileReason } from "$lib/format";
  import type { ScreenTile } from "$lib/types";

  /** How often the tile list (online, Client support) is refreshed. */
  const TILES_REFRESH_MS = 5000;

  let tiles = $state<ScreenTile[]>([]);
  let loadError = $state("");
  let ended = $state(false);
  let frames = $state<Record<string, { url: string; at: number }>>({});
  let onScreenSince = $state<Record<string, number>>({});
  let now = $state(Date.now());
  /** The enlarged PC and when it was opened, or null on the grid. */
  let enlarged = $state<{ pcId: string; since: number } | null>(null);
  let enlargedTile = $derived(tiles.find((tile) => tile.pc_id === enlarged?.pcId));

  let socket: WebSocket | undefined;
  let observer: IntersectionObserver | undefined;

  function report() {
    if (socket?.readyState !== WebSocket.OPEN) return;
    // The grid is hidden behind the enlarged view, so no tile is on screen.
    const visible = document.hidden || enlarged ? [] : Object.keys(onScreenSince);
    const pcId = document.hidden ? null : (enlarged?.pcId ?? null);
    socket.send(JSON.stringify({ visible, enlarged: pcId }));
  }

  function enlarge(pcId: string | null) {
    enlarged = pcId === null ? null : { pcId, since: Date.now() };
    report();
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && enlarged) enlarge(null);
  }

  /** Watch whether a tile is on screen; its PC id is in `data-pc`. */
  function observe(node: HTMLElement) {
    observer?.observe(node);
    return { destroy: () => observer?.unobserve(node) };
  }

  async function loadTiles() {
    try {
      tiles = await getScreenTiles();
      loadError = "";
    } catch (error) {
      loadError = error instanceof Error ? error.message : String(error);
    }
  }

  onMount(() => {
    observer = new IntersectionObserver((entries) => {
      const next = { ...onScreenSince };
      for (const entry of entries) {
        const pcId = (entry.target as HTMLElement).dataset.pc ?? "";
        if (entry.isIntersecting) next[pcId] ??= Date.now();
        else delete next[pcId];
      }
      onScreenSince = next;
      report();
    });

    const scheme = location.protocol === "https:" ? "wss" : "ws";
    socket = new WebSocket(`${scheme}://${location.host}/web-admin/screens/feed`);
    socket.binaryType = "arraybuffer";
    socket.onopen = report;
    // The Admin closes the feed when Screen Monitoring is turned off.
    socket.onclose = () => (ended = true);
    // Newest frame wins: the Admin sends a PC's next frame only once this one
    // is acknowledged, so acknowledge it after it is decoded and shown.
    socket.onmessage = async (event: MessageEvent<ArrayBuffer>) => {
      const bytes = new Uint8Array(event.data);
      const idLength = bytes[0];
      const pcId = new TextDecoder().decode(bytes.subarray(1, 1 + idLength));
      const url = URL.createObjectURL(
        new Blob([bytes.subarray(1 + idLength)], { type: "image/jpeg" }),
      );
      const image = new Image();
      image.src = url;
      // A frame that fails to decode is still acknowledged, so the next comes.
      await image.decode().catch(() => undefined);
      const previous = frames[pcId];
      frames[pcId] = { url, at: Date.now() };
      if (previous) URL.revokeObjectURL(previous.url);
      if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify({ ack: pcId }));
    };

    void loadTiles();
    const refresh = setInterval(loadTiles, TILES_REFRESH_MS);
    const tick = setInterval(() => (now = Date.now()), 1000);
    document.addEventListener("visibilitychange", report);
    return () => {
      clearInterval(refresh);
      clearInterval(tick);
      document.removeEventListener("visibilitychange", report);
      observer?.disconnect();
      socket?.close();
      Object.values(frames).forEach((frame) => URL.revokeObjectURL(frame.url));
    };
  });
</script>

<svelte:window onkeydown={onKeydown} />

<div class="space-y-4">
  {#if ended}
    <p class="text-sm text-muted-foreground">Screen Feed ended. Reload to watch again.</p>
  {/if}
  {#if loadError}
    <p class="text-sm text-destructive">Couldn't load the PCs: {loadError}</p>
  {/if}
  {#if enlarged}
    {@const frame = frames[enlarged.pcId]}
    {@const reason = enlargedTile
      ? screenTileReason(enlargedTile.feed, frame?.at ?? null, enlarged.since, now)
      : "Connecting…"}
    <section class="space-y-2" data-enlarged={enlarged.pcId}>
      <div class="flex items-center gap-2">
        <Button variant="outline" size="sm" onclick={() => enlarge(null)}>
          <ArrowLeftIcon />
          Back to grid
        </Button>
        <h2 class="truncate text-sm font-medium">{enlargedTile?.name ?? enlarged.pcId}</h2>
      </div>
      <div class="relative aspect-video w-full overflow-hidden rounded-lg border bg-muted">
        {#if reason === null && frame}
          <img
            src={frame.url}
            alt="Screen Feed of {enlargedTile?.name ?? enlarged.pcId}"
            class="absolute inset-0 h-full w-full object-contain"
          />
        {:else}
          <p
            class="absolute inset-0 flex items-center justify-center p-2 text-center text-sm text-muted-foreground"
          >
            {reason}
          </p>
        {/if}
      </div>
    </section>
  {/if}
  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 lg:grid-cols-4" class:hidden={enlarged}>
    {#each tiles as tile (tile.pc_id)}
      {@const frame = frames[tile.pc_id]}
      {@const reason = screenTileReason(
        tile.feed,
        frame?.at ?? null,
        onScreenSince[tile.pc_id] ?? null,
        now,
      )}
      <figure
        class="min-w-0 overflow-hidden rounded-lg border"
        data-pc={tile.pc_id}
        use:observe
      >
        <button
          type="button"
          class="relative block aspect-video w-full cursor-zoom-in bg-muted"
          aria-label="Enlarge {tile.name}"
          onclick={() => enlarge(tile.pc_id)}
        >
          {#if reason === null && frame}
            <img
              src={frame.url}
              alt="Screen Feed of {tile.name}"
              class="absolute inset-0 h-full w-full object-contain"
            />
          {:else}
            <p
              class="absolute inset-0 flex items-center justify-center p-2 text-center text-xs text-muted-foreground"
            >
              {reason}
            </p>
          {/if}
        </button>
        <figcaption class="truncate px-2 py-1 text-xs">{tile.name}</figcaption>
      </figure>
    {/each}
  </div>
</div>
