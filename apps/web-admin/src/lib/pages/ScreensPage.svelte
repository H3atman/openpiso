<script lang="ts">
  // Screen Monitoring (ADR-0094): one tile per visible PC, in a grid that
  // never rearranges. One socket carries the Screen Frames of every tile on
  // screen as `[id length: u8][PC id][JPEG]`; the page reports its tiles on
  // screen up the same socket, and the Admin captures only those PCs. A
  // hidden tab reports none, which ends watching until it is shown again.
  // Watching lasts while this page is mounted.
  import { onMount } from "svelte";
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

  let socket: WebSocket | undefined;
  let observer: IntersectionObserver | undefined;

  function report() {
    if (socket?.readyState !== WebSocket.OPEN) return;
    const visible = document.hidden ? [] : Object.keys(onScreenSince);
    socket.send(JSON.stringify({ visible }));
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

<div class="space-y-4">
  {#if ended}
    <p class="text-sm text-muted-foreground">Screen Feed ended. Reload to watch again.</p>
  {/if}
  {#if loadError}
    <p class="text-sm text-destructive">Couldn't load the PCs: {loadError}</p>
  {/if}
  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 lg:grid-cols-4">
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
        <div class="relative aspect-video bg-muted">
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
        </div>
        <figcaption class="truncate px-2 py-1 text-xs">{tile.name}</figcaption>
      </figure>
    {/each}
  </div>
</div>
