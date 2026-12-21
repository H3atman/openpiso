// @vitest-environment jsdom
import { tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import LayoutDashboardIcon from "@lucide/svelte/icons/layout-dashboard";
import SettingsIcon from "@lucide/svelte/icons/settings";
import TicketIcon from "@lucide/svelte/icons/ticket";
import { settingsSections } from "$lib/routing";
import { createMatchMedia } from "../../test/match-media";
import type { NavItem } from "$lib/types";
import AppSidebarHarness from "./AppSidebarHarness.svelte";
import * as api from "../api";
import { toast } from "svelte-sonner";

vi.mock("../api", () => ({
  getAppUpdate: vi.fn(),
  acknowledgeAppUpdate: vi.fn(),
}));
vi.mock("svelte-sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}));
const updateState = {
  currentVersion: "0.11.5",
  currentSchemaVersion: 58,
  autoCheck: true,
  lastCheckedAt: null,
  rollbacks: [],
  runningSessionCount: 0,
};
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.getAppUpdate).mockResolvedValue(updateState);
});
// Bits UI schedules body-scroll-lock cleanup for 24ms after teardown.
const BODY_SCROLL_LOCK_CLEANUP_MS = 30;

const settingsItem = {
  id: "/admin/settings",
  title: "Settings",
  icon: SettingsIcon,
  children: settingsSections.map((section) => ({
    id: `/admin/settings/${section.id}`,
    title: section.label,
  })),
};

const searchNavItems: NavItem[] = [
  { id: "/admin/dashboard", title: "Dashboard", icon: LayoutDashboardIcon },
  {
    id: "/admin/vouchers",
    title: "Vouchers",
    icon: TicketIcon,
    group: "Money",
  },
  { ...settingsItem, group: "System" },
];

function setMatchMedia(matches: boolean): void {
  vi.stubGlobal("matchMedia", createMatchMedia(matches));
}

function renderSidebar(
  activeId: string,
  options: { items?: NavItem[]; mobile?: boolean } = {},
) {
  const { items = [settingsItem], mobile = true } = options;
  setMatchMedia(mobile);
  const onSelect = vi.fn((event: MouseEvent) => event.preventDefault());
  const view = render(AppSidebarHarness, {
    props: {
      items,
      activeId,
      onSelect,
    },
  });

  return { view, onSelect };
}

async function openMobileSidebar(): Promise<void> {
  fireEvent.click(screen.getByRole("button", { name: "Toggle Sidebar" }));
  await tick();
}

async function toggleSettings(): Promise<void> {
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  await tick();
}

afterEach(async () => {
  const dialog = screen.queryByRole("dialog");
  const closeButton = screen.queryByRole("button", { name: "Close" });
  if (dialog?.getAttribute("data-state") === "open" && closeButton) {
    fireEvent.click(closeButton);
    await tick();
    await new Promise<void>((resolve) => setTimeout(resolve, 30));
  }
  await new Promise<void>((resolve) =>
    setTimeout(resolve, BODY_SCROLL_LOCK_CLEANUP_MS),
  );
  cleanup();
  await new Promise<void>((resolve) =>
    setTimeout(resolve, BODY_SCROLL_LOCK_CLEANUP_MS),
  );
  vi.unstubAllGlobals();
});

describe("AppSidebar mobile App Update", () => {
  it("reports restart results without opening the mobile sidebar, then opens the panel by tap", async () => {
    vi.mocked(api.getAppUpdate).mockResolvedValue({
      ...updateState,
      lastResult: { from: "0.11.4", to: "0.11.5", ok: true },
    });
    vi.mocked(api.acknowledgeAppUpdate).mockResolvedValue(updateState);
    renderSidebar("/admin/dashboard");
    await waitFor(() =>
      expect(toast.success).toHaveBeenCalledWith("Updated to v0.11.5"),
    );
    await openMobileSidebar();
    fireEvent.click(
      await screen.findByRole("button", { name: "App Update · v0.11.5" }),
    );
    await tick();
    expect(
      screen
        .getByRole("dialog", { name: "App Update" })
        .getAttribute("data-state"),
    ).toBe("open");
    expect(screen.getByRole("button", { name: "Check now" })).toBeTruthy();
  });
});

describe("AppSidebar mobile Settings submenu", () => {
  it("renders every Settings section in the phone navigation sheet", async () => {
    renderSidebar("/admin/dashboard");
    await openMobileSidebar();
    await toggleSettings();

    expect(
      screen.getAllByRole("link").map((link) => link.textContent?.trim()),
    ).toEqual(settingsSections.map((section) => section.label));
  });

  it.each([
    ["the Settings route", "/admin/settings"],
    ["a Settings section route", "/admin/settings/shop"],
  ])("expands when the active route is %s", async (_description, activeId) => {
    renderSidebar(activeId);
    await openMobileSidebar();

    expect(screen.getByRole("link", { name: "Shop" })).toBeTruthy();
  });

  it("lets the parent toggle without navigating or closing the sheet", async () => {
    const { onSelect } = renderSidebar("/admin/dashboard");
    await openMobileSidebar();

    await toggleSettings();
    expect(onSelect).not.toHaveBeenCalled();
    expect(screen.getByRole("link", { name: "Shop" })).toBeTruthy();

    await toggleSettings();
    expect(screen.queryByRole("link", { name: "Shop" })).toBeNull();
    expect(screen.getByRole("button", { name: "Settings" })).toBeTruthy();
  });

  it("navigates through a child and closes the sheet", async () => {
    const { onSelect } = renderSidebar("/admin/dashboard");
    await openMobileSidebar();
    await toggleSettings();
    fireEvent.click(screen.getByRole("link", { name: "Shop" }));
    await tick();

    expect(onSelect).toHaveBeenCalledWith(
      expect.any(MouseEvent),
      "/admin/settings/shop",
    );
    expect(screen.getByRole("dialog").getAttribute("data-state")).toBe(
      "closed",
    );
  });
});

describe("AppSidebar navigation search", () => {
  it("renders search directly above Dashboard with / keycap and clear button", async () => {
    renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: false,
    });

    const input = screen.getByRole("combobox", { name: "Search navigation" });
    const dashboardLink = screen.getByRole("link", { name: "Dashboard" });
    expect(
      Boolean(
        input.compareDocumentPosition(dashboardLink) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ),
    ).toBe(true);
    expect(input.getAttribute("placeholder")).toBe("Search");
    expect(screen.getByText("/").tagName).toBe("KBD");
    expect(screen.queryByRole("button", { name: "Clear search" })).toBeNull();

    await fireEvent.input(input, { target: { value: "Appearance" } });
    expect(screen.queryByText("/")).toBeNull();

    const clearButton = screen.getByRole("button", { name: "Clear search" });
    await fireEvent.click(clearButton);
    expect((input as HTMLInputElement).value).toBe("");
    expect(document.activeElement).toBe(input);
    expect(screen.getByText("/").tagName).toBe("KBD");
  });

  it("targets the Security section when selecting Web Admin PIN", async () => {
    const { onSelect } = renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: true,
    });
    await openMobileSidebar();

    const input = screen.getByRole("combobox", { name: "Search navigation" });
    await fireEvent.input(input, { target: { value: "Web Admin PIN" } });

    const option = screen.getByRole("option", { name: /Web Admin PIN/i });
    expect(option.getAttribute("href")).toBe("/admin/settings/security");

    await fireEvent.click(option);
    await tick();

    expect(onSelect).toHaveBeenCalledWith(
      expect.any(MouseEvent),
      "/admin/settings/security",
      expect.any(String),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("navigates to the Appearance settings section and supports keyboard arrows, Enter, and Escape", async () => {
    const { onSelect } = renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: false,
    });

    // Open Settings submenu so we can verify NavMain state survives searching.
    await toggleSettings();
    expect(screen.getByRole("link", { name: "Shop" })).toBeTruthy();

    const input = screen.getByRole("combobox", { name: "Search navigation" });
    await fireEvent.input(input, { target: { value: "a" } });

    const options = screen.getAllByRole("option");
    expect(options.length).toBeGreaterThan(1);
    expect(options[0].getAttribute("aria-selected")).toBe("true");
    expect(input.getAttribute("aria-activedescendant")).toBe(options[0].id);

    await fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options[1].getAttribute("aria-selected")).toBe("true");
    expect(input.getAttribute("aria-activedescendant")).toBe(options[1].id);

    await fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[0].getAttribute("aria-selected")).toBe("true");

    // Escape clears search and restores NavMain with Settings still open.
    await fireEvent.keyDown(input, { key: "Escape" });
    expect((input as HTMLInputElement).value).toBe("");
    expect(screen.getByRole("link", { name: "Shop" })).toBeTruthy();

    // Selecting Appearance via Enter navigates to the Appearance settings section.
    await fireEvent.input(input, { target: { value: "Appearance" } });
    const appearanceOption = screen.getByRole("option", {
      name: /^Appearance\s+Settings$/i,
    });
    expect(appearanceOption.getAttribute("href")).toBe(
      "/admin/settings/appearance",
    );

    await fireEvent.keyDown(input, { key: "Enter" });
    await tick();

    expect(onSelect).toHaveBeenCalledWith(
      expect.any(MouseEvent),
      "/admin/settings/appearance",
      undefined,
    );
    expect((input as HTMLInputElement).value).toBe("");
  });

  it("shows empty feedback when nothing matches", async () => {
    renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: false,
    });

    const input = screen.getByRole("combobox", { name: "Search navigation" });
    await fireEvent.input(input, { target: { value: "zzzz-no-match" } });

    expect(screen.queryByRole("listbox")).toBeNull();
    expect(screen.getByRole("status").textContent).toMatch(/No results found/i);
  });

  it("allows modified clicks without clearing search or closing mobile sheet", async () => {
    const { onSelect } = renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: true,
    });
    await openMobileSidebar();

    const input = screen.getByRole("combobox", { name: "Search navigation" });
    await fireEvent.input(input, { target: { value: "Appearance" } });

    const option = screen.getByRole("option", {
      name: /^Appearance\s+Settings$/i,
    });
    await fireEvent.click(option, { ctrlKey: true });
    await tick();

    expect(onSelect).toHaveBeenCalledWith(
      expect.any(MouseEvent),
      "/admin/settings/appearance",
      undefined,
    );
    expect((input as HTMLInputElement).value).toBe("Appearance");
    expect(screen.getByRole("dialog").getAttribute("data-state")).toBe("open");
  });

  it("expands a collapsed desktop sidebar from the icon trigger or global / shortcut", async () => {
    renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: false,
    });

    // Collapse desktop sidebar.
    await fireEvent.click(
      screen.getAllByRole("button", { name: "Toggle Sidebar" })[0],
    );
    await tick();

    const iconTrigger = screen.getByRole("button", {
      name: "Search navigation",
    });
    await fireEvent.click(iconTrigger);
    await tick();

    expect(document.activeElement).toBe(
      screen.getByRole("combobox", { name: "Search navigation" }),
    );

    // Collapse again and re-open via global `/` shortcut.
    await fireEvent.click(
      screen.getAllByRole("button", { name: "Toggle Sidebar" })[0],
    );
    await tick();
    (document.activeElement as HTMLElement | null)?.blur();

    await fireEvent.keyDown(window, { key: "/" });
    await tick();

    expect(document.activeElement).toBe(
      screen.getByRole("combobox", { name: "Search navigation" }),
    );
  });

  it("opens the mobile sheet and focuses search on /, but avoids auto-focusing search on normal hamburger tap", async () => {
    renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: true,
    });

    // Normal hamburger tap should not auto-focus the search input.
    await openMobileSidebar();

    const inputAfterTap = screen.getByRole("combobox", {
      name: "Search navigation",
    });
    expect(document.activeElement).not.toBe(inputAfterTap);

    // Close the mobile sheet, then press `/` globally.
    await fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await tick();
    await new Promise<void>((resolve) => setTimeout(resolve, 30));

    await fireEvent.keyDown(window, { key: "/" });
    await tick();

    await waitFor(() => {
      expect(screen.getByRole("dialog").getAttribute("data-state")).toBe(
        "open",
      );
      expect(document.activeElement).toBe(
        screen.getByRole("combobox", { name: "Search navigation" }),
      );
    });
  });

  it("does not steal / from editable inputs, IME composition, modified/handled events, or open overlays", async () => {
    renderSidebar("/admin/dashboard", {
      items: searchNavItems,
      mobile: true,
    });

    // Input element
    const externalInput = document.createElement("input");
    document.body.appendChild(externalInput);
    try {
      externalInput.focus();
      await fireEvent.keyDown(externalInput, { key: "/" });
      await tick();
      expect(screen.queryByRole("dialog")).toBeNull();
    } finally {
      externalInput.remove();
    }

    // IME composing
    await fireEvent.keyDown(window, { key: "/", isComposing: true });
    await tick();
    expect(screen.queryByRole("dialog")).toBeNull();

    // Modified shortcut
    await fireEvent.keyDown(window, { key: "/", ctrlKey: true });
    await tick();
    expect(screen.queryByRole("dialog")).toBeNull();

    // Already defaultPrevented
    const handledEvent = new KeyboardEvent("keydown", {
      key: "/",
      cancelable: true,
    });
    handledEvent.preventDefault();
    window.dispatchEvent(handledEvent);
    await tick();
    expect(screen.queryByRole("dialog")).toBeNull();

    // Open overlay/menu
    const overlay = document.createElement("div");
    overlay.setAttribute("role", "menu");
    overlay.setAttribute("data-state", "open");
    document.body.appendChild(overlay);
    try {
      await fireEvent.keyDown(window, { key: "/" });
      await tick();
      expect(screen.queryByRole("dialog")).toBeNull();
    } finally {
      overlay.remove();
    }
  });
});
