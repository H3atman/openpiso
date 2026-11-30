<script lang="ts">
  // Screen Monitoring (ADR-0094), thin slice: one socket carries every PC's
  // Screen Frames as `[id length: u8][PC id][JPEG]`; each PC's newest frame is
  // shown as an image. Watching lasts while this page is mounted.
  import { onMount } from "svelte";

  let frames = $state<Record<string, string>>({});
  let status = $state("Connecting…");

  onMount(() => {
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    const socket = new WebSocket(`${scheme}://${location.host}/web-admin/screens/feed`);
    socket.binaryType = "arraybuffer";
    socket.onopen = () => (status = "Waiting for a Screen Frame…");
    // The Admin closes the feed when Screen Monitoring is turned off.
    socket.onclose = () => (status = "Screen Feed ended. Reload to watch again.");
    socket.onmessage = (event: MessageEvent<ArrayBuffer>) => {
      const bytes = new Uint8Array(event.data);
      const idLength = bytes[0];
      const pcId = new TextDecoder().decode(bytes.subarray(1, 1 + idLength));
      const url = URL.createObjectURL(
        new Blob([bytes.subarray(1 + idLength)], { type: "image/jpeg" }),
      );
      const previous = frames[pcId];
      frames[pcId] = url;
      if (previous) URL.revokeObjectURL(previous);
      status = "";
    };
    return () => {
      socket.close();
      Object.values(frames).forEach((url) => URL.revokeObjectURL(url));
    };
  });
</script>

<div class="space-y-4">
  {#if status}
    <p class="text-sm text-muted-foreground">{status}</p>
  {/if}
  <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
    {#each Object.entries(frames) as [pcId, url] (pcId)}
      <figure class="overflow-hidden rounded-lg border">
        <img src={url} alt="Screen Feed of {pcId}" class="block w-full" />
        <figcaption class="px-2 py-1 text-xs text-muted-foreground">{pcId}</figcaption>
      </figure>
    {/each}
  </div>
</div>
