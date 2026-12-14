<script lang="ts">
	import type { NavItem } from "$lib/types";
	import NavMain from "./nav-main.svelte";
	import NavUser from "./nav-user.svelte";
	import AppUpdate from "./app-update.svelte";
	import SidebarSearch from "./sidebar-search.svelte";
	import * as Sidebar from "$lib/components/ui/sidebar/index.js";
	import BrandLogo from "./brand-logo.svelte";
	import type { ComponentProps } from "svelte";

	let {
		ref = $bindable(null),
		items,
		activeId,
		onSelect,
		onLogout,
		user,
		collapsible = "icon",
		...restProps
	}: ComponentProps<typeof Sidebar.Root> & {
		items: NavItem[];
		activeId: string;
		onSelect: (event: MouseEvent, id: string, target?: string) => void;
		onLogout: () => void;
		user: { name: string; email: string };
	} = $props();

	const sidebar = Sidebar.useSidebar();
	let query = $state("");
	let pendingFocus = $state(false);

	const visibleItems = $derived(items.filter((item) => !item.enableInSecurity));
	const showSearchResults = $derived(query.trim().length > 0);

	$effect(() => {
		if (sidebar.isMobile ? !sidebar.openMobile : !sidebar.open) query = "";
	});

	function requestSearchFocus() {
		pendingFocus = true;
		if (sidebar.isMobile) {
			sidebar.setOpenMobile(true);
		} else if (!sidebar.open) {
			sidebar.setOpen(true);
		}
	}

	function handleGlobalKeydown(event: KeyboardEvent) {
		if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
		if (event.key !== "/" || event.metaKey || event.ctrlKey || event.altKey) {
			return;
		}
		const target = event.target;
		if (target instanceof HTMLElement && (target.isContentEditable ||
			target.closest('input, textarea, select, [contenteditable="true"], [role="textbox"], [role="combobox"]'))) return;

		// The mobile sidebar is a dialog itself. Other overlays keep their focus.
		if (document.querySelector(
			':is(dialog[open], [role="dialog"], [role="alertdialog"], [aria-modal="true"], [role="menu"]):not([data-sidebar="sidebar"], [hidden], [data-state="closed"])',
		)) return;

		event.preventDefault();
		requestSearchFocus();
	}
</script>

<svelte:window onkeydown={handleGlobalKeydown} />

<AppUpdate>
	{#snippet children(updateRow)}
		<Sidebar.Root bind:ref {collapsible} {...restProps}>
			<Sidebar.Header>
				<Sidebar.Menu>
					<Sidebar.MenuItem>
						<Sidebar.MenuButton size="lg" class="cursor-default">
							{#snippet child({ props })}
								<div {...props}>
									<BrandLogo variant="symbol" class="size-8 shrink-0" />
									<div class="grid flex-1 text-start text-sm leading-tight">
										<span class="truncate font-semibold">OpenPiso</span>
										<span class="truncate text-xs">Admin Panel</span>
									</div>
								</div>
							{/snippet}
						</Sidebar.MenuButton>
					</Sidebar.MenuItem>
				</Sidebar.Menu>
			</Sidebar.Header>
			<Sidebar.Content>
				<SidebarSearch
					{items}
					bind:query
					bind:pendingFocus
					onRequestExpandSearch={requestSearchFocus}
					{onSelect}
				/>
				<div hidden={showSearchResults} class:contents={!showSearchResults}>
					<NavMain items={visibleItems} {activeId} {onSelect} />
				</div>
			</Sidebar.Content>
			<Sidebar.Footer>
				{@render updateRow()}
				<NavUser {user} {onLogout} />
			</Sidebar.Footer>
			<Sidebar.Rail />
		</Sidebar.Root>
	{/snippet}
</AppUpdate>
