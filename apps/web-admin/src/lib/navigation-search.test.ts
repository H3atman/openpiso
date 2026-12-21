import { describe, expect, it } from "vitest";
import SettingsIcon from "@lucide/svelte/icons/settings";
import { settingsSections } from "./routing";
import { searchNavigation } from "./navigation-search";

const items = [
  { id: "/admin/dashboard", title: "Dashboard", icon: SettingsIcon },
  {
    id: "/admin/settings",
    title: "Settings",
    icon: SettingsIcon,
    children: settingsSections.map(({ id, label }) => ({
      id: `/admin/settings/${id}`,
      title: label,
    })),
  },
];

describe("navigation search", () => {
  it("ranks titles ahead of matches in the containing section", () => {
    expect(searchNavigation(items, "   SHOP  ")[0].title).toBe("Shop");
    expect(searchNavigation(items, "grace shop offline")[0].title).toBe("Offline grace seconds");
    expect(searchNavigation(items, "coin-device")[0].title).toBe("Coin Device");
    expect(searchNavigation(items, "PIN").map((item) => item.title)).not.toContain("Spin duration");
    expect(searchNavigation(items, "   ")).toEqual([]);
  });

  it.each([
    ["Screens", "Screen Monitoring", "/admin/screens"],
    ["Diagnostics", "Diagnostics Mode", "/admin/diagnostics"],
  ] as const)("routes hidden %s to its switch and visible results to the page", (title, target, id) => {
    const page = { id, title, icon: SettingsIcon };
    const disabled = [...items, { ...page, enableInSecurity: target }];
    const hidden = searchNavigation(disabled, title);
    expect(searchNavigation(disabled, target)[0].title).toBe(target);
    expect(hidden[0]).toMatchObject({
      title,
      id: "/admin/settings/security",
      target,
      group: `Settings › Security · Turn on ${target}`,
    });
    const visible = searchNavigation([...items, page], title);
    expect(visible[0].id).toBe(id);
    expect(visible[0].target).toBeUndefined();
  });
});
