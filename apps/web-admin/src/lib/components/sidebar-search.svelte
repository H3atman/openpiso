<script lang="ts">
	import SearchIcon from "@lucide/svelte/icons/search";
	import XIcon from "@lucide/svelte/icons/x";
	import * as Sidebar from "$lib/components/ui/sidebar/index.js";
	import { searchNavigation } from "$lib/navigation-search";
	import type { NavItem } from "$lib/types";

	let {
		items,
		query = $bindable(""),
		pendingFocus = $bindable(false),
		onRequestExpandSearch,
		onSelect,
	}: {
		items: NavItem[];
		query?: string;
		pendingFocus?: boolean;
		onRequestExpandSearch: () => void;
		onSelect: (event: MouseEvent, id: string, target?: string) => void;
	} = $props();

	const sidebar = Sidebar.useSidebar();
	const RESULTS_LIST_ID = "sidebar-search-results";

	let inputEl = $state<HTMLInputElement | null>(null);
	let activeResultIndex = $state(0);

	const isCollapsedDesktop = $derived(
		!sidebar.isMobile && sidebar.state === "collapsed",
	);
	const isSearching = $derived(query.trim().length > 0);
	const results = $derived(isSearching ? searchNavigation(items, query) : []);
	const hasResults = $derived(results.length > 0);

	function resultElementId(index: number): string {
		return `sidebar-search-result-${index}`;
	}

	function clearSearch() {
		query = "";
		activeResultIndex = 0;
	}

	function isPlainPrimaryClick(event: MouseEvent): boolean {
		return (
			event.button === 0 &&
			!event.ctrlKey &&
			!event.metaKey &&
			!event.shiftKey &&
			!event.altKey
		);
	}

	function handleResultClick(
		event: MouseEvent,
		item: { id: string; target?: string },
	) {
		onSelect(event, item.id, item.target);

		if (isPlainPrimaryClick(event)) {
			clearSearch();
			sidebar.setOpenMobile(false);
		}
	}

	function handleSearchKeyDown(event: KeyboardEvent) {
		if (event.isComposing || event.keyCode === 229 || event.defaultPrevented) return;

		if (event.key === "Escape" && isSearching) {
			event.preventDefault();
			event.stopPropagation();
			clearSearch();
			return;
		}

		if (!hasResults) return;

		if (event.key === "ArrowDown") {
			event.preventDefault();
			activeResultIndex = (activeResultIndex + 1) % results.length;
			return;
		}

		if (event.key === "ArrowUp") {
			event.preventDefault();
			activeResultIndex =
				(activeResultIndex - 1 + results.length) % results.length;
			return;
		}

		if (event.key === "Enter") {
			event.preventDefault();
			document.getElementById(resultElementId(activeResultIndex))?.click();
		}
	}

	$effect(() => {
		const maxIndex = Math.max(results.length - 1, 0);
		if (activeResultIndex > maxIndex) {
			activeResultIndex = maxIndex;
		}
	});

	$effect(() => {
		if (!isSearching || !results[activeResultIndex]) return;
		document
			.getElementById(resultElementId(activeResultIndex))
			?.scrollIntoView?.({ block: "nearest" });
	});

	$effect(() => {
		if (!pendingFocus || !inputEl) return;
		inputEl.focus();
		inputEl.select();
		pendingFocus = false;
	});
</script>

<Sidebar.Group class={isSearching && !isCollapsedDesktop ? "" : "pb-0"}>
	{#if isCollapsedDesktop}
		<Sidebar.Menu>
			<Sidebar.MenuItem>
				<Sidebar.MenuButton
					tooltipContent="Search (/)"
					aria-label="Search navigation"
					onclick={onRequestExpandSearch}
				>
					<SearchIcon aria-hidden="true" />
					<span>Search</span>
				</Sidebar.MenuButton>
			</Sidebar.MenuItem>
		</Sidebar.Menu>
	{:else}
		<div class="flex flex-col gap-2">
			<div
				class="sticky top-0 z-10 bg-sidebar flex min-h-11 items-center gap-2 rounded-md px-2 py-1 text-sm font-medium text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-within:bg-sidebar-accent/50 focus-within:text-sidebar-foreground focus-within:ring-2 focus-within:ring-sidebar-ring md:min-h-8"
			>
				<SearchIcon
					class="size-4 shrink-0 text-muted-foreground"
					aria-hidden="true"
				/>
				<input
					bind:this={inputEl}
					type="search"
					bind:value={query}
					oninput={() => {
						activeResultIndex = 0;
					}}
					onkeydown={handleSearchKeyDown}
					placeholder="Search"
					aria-label="Search navigation"
					role="combobox"
					aria-autocomplete="list"
					aria-expanded={isSearching && hasResults}
					aria-controls={isSearching && hasResults
						? RESULTS_LIST_ID
						: undefined}
					aria-activedescendant={isSearching && results[activeResultIndex]
						? resultElementId(activeResultIndex)
						: undefined}
					aria-keyshortcuts="/"
					autocomplete="off"
					class="h-full min-w-0 flex-1 bg-transparent text-base text-sidebar-foreground placeholder:text-muted-foreground outline-none md:text-sm [&::-webkit-search-cancel-button]:hidden"
				/>
				{#if isSearching}
					<button
						type="button"
						aria-label="Clear search"
						class="inline-flex size-6 max-md:size-11 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-sidebar-accent hover:text-sidebar-accent-foreground"
						onclick={() => {
							clearSearch();
							inputEl?.focus();
						}}
					>
						<XIcon class="size-3.5" aria-hidden="true" />
					</button>
				{:else}
					<kbd
						aria-hidden="true"
						class="pointer-events-none inline-flex h-5 min-w-5 shrink-0 select-none items-center justify-center rounded bg-muted px-1 font-sans text-xs font-medium text-muted-foreground"
					>
						/
					</kbd>
				{/if}
			</div>

			<p role="status" class={isSearching && !hasResults ? "px-2 py-6 text-center text-xs text-muted-foreground" : "sr-only"}>{isSearching && !hasResults ? "No results found" : ""}</p>
			{#if isSearching && hasResults}
				<Sidebar.Menu
					id={RESULTS_LIST_ID}
					role="listbox"
					aria-label="Search results"
				>
					{#each results as item, index (item.title + item.id)}
						{@const Icon = item.icon}
						<Sidebar.MenuItem role="presentation">
							<Sidebar.MenuButton
								isActive={index === activeResultIndex}
								class="h-auto min-h-10 scroll-mt-14 items-start py-1.5 md:scroll-mt-10"
							>
								{#snippet child({ props })}
									<a
										{...props}
										id={resultElementId(index)}
										href={item.id}
										role="option"
										aria-selected={index === activeResultIndex}
										tabindex={-1}
										onmousemove={() => {
											activeResultIndex = index;
										}}
										onclick={(event) => handleResultClick(event, item)}
									>
										<Icon
											class="mt-0.5 size-4 shrink-0 text-muted-foreground"
											aria-hidden="true"
										/>
										<span class="min-w-0 flex-1">
											<span
												class="block whitespace-normal text-sm font-medium text-sidebar-foreground"
											>
												{item.title}
											</span>
											{#if item.group}
												<span
													class="block whitespace-normal text-xs text-muted-foreground"
												>
													{item.group}
												</span>
											{/if}
										</span>
									</a>
								{/snippet}
							</Sidebar.MenuButton>
						</Sidebar.MenuItem>
					{/each}
				</Sidebar.Menu>
			{/if}
		</div>
	{/if}
</Sidebar.Group>
