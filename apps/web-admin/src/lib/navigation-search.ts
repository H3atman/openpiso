import type { NavItem } from "./types";
import { settingsSections, type SettingsSection } from "./routing";

// Targets are field IDs, card titles, or explicit data-setting keys. Keep the index
// independent of the lazy-loaded settings screens and their private values.
export const settingTargets: Record<SettingsSection, Record<string, string>> = {
  points: {
    "economy-earn-pesos": "Credits per point",
    "Redemption Tiers": "Redemption tiers",
  },
  "coin-promo": {
    "coin-promo-enabled": "Enable Coin Promo",
    "Bonus tiers": "Bonus tiers",
  },
  attendance: {
    "Current Attendance Exposure": "Current Attendance Exposure",
    "attendance-enabled": "Enable Attendance Reward",
    "attendance-threshold": "Daily threshold",
    "attendance-reward-minutes": "Reward minutes",
    "attendance-claim-window": "Claim window",
  },
  wheel: {
    "wheel-enabled": "Wheel enabled",
    "wheel-password-required": "Require password to spin",
    "wheel-free-spin-cap": "Free spin cap",
    "wheel-bokya-rate": "Bokya rate",
    "wheel-spin-duration": "Spin duration",
    Segments: "Wheel segments and prizes",
  },
  "coin-device": {
    "Serial settings": "Serial settings",
    "coin-com-port": "COM port",
    "coin-baud-rate": "Baud rate",
    "coin-set-pin": "Set pin",
    "coin-coin-pin": "Coin pin",
    "coin-pin-polarity": "Coin pin polarity",
    "coin-gap-ms": "Inter-coin gap",
    "coin-inactivity": "Inactivity timeout",
    "coin-hard-cap": "Hard cap",
    "pulse-map": "Pulse map",
    "Coin Calibration": "Coin Calibration",
    "Acceptor Health": "Acceptor Health",
  },
  shop: {
    "shop-name": "Shop name",
    "shutdown-grace-seconds": "Shutdown grace seconds",
    "offline-grace-seconds": "Offline grace seconds",
    "Shop Rate": "Shop Rate",
    "shop-rate-amount": "Shop Rate amount",
    "shop-rate-seconds": "Shop Rate seconds",
    "Shop Hours": "Shop Hours",
    "last-call-lead": "Last Call lead minutes",
    "Shop Override": "Shop Override",
    "shop-override-expires-at": "Shop Override expiration",
  },
  pcs: {
    "Pre-register a PC": "Pre-register a PC",
    "new-pc-ip": "Static IP",
    "Registered PCs": "Registered PCs",
  },
  "pc-monitoring": {
    "Incident detection": "Incident detection",
    "Client Recovery Escalation": "Client Recovery Escalation",
  },
  telegram: { "telegram-bot": "Telegram bot and chat" },
  autostart: { "Start at logon": "Start the Central Terminal at logon" },
  security: {
    "Diagnostics Mode": "Diagnostics Mode",
    "Screen Monitoring": "Screen Monitoring",
    "Owner PIN (Client)": "Owner PIN",
    "Web Admin PIN (this console)": "Web Admin PIN",
  },
  appearance: {
    "Shop accent": "Shop accent color",
    "Web admin": "Web Admin light or dark mode",
    Kiosk: "Kiosk light or dark mode",
    Client: "Client light or dark mode",
  },
};

interface Result {
  id: string;
  title: string;
  group: string;
  icon: NavItem["icon"];
  target?: string;
}

const normalize = (text: string) => text.toLowerCase().replace(/[-\s]+/g, " ").trim();

export function searchNavigation(items: NavItem[], query: string): Result[] {
  const needle = normalize(query);
  if (!needle) return [];
  const words = needle.split(" ");
  const results: Result[] = [];
  function add(result: Result, section = "") {
    // "PIN" should find PINs without matching every "spin" setting.
    const text = normalize(`${section} ${result.title}`).split(" ");
    if (words.every((word) => text.some((part) => part.startsWith(word)))) results.push(result);
  }

  for (const { id, title, group, icon, children, enableInSecurity } of items) {
    if (enableInSecurity) {
      add({
        id: "/admin/settings/security",
        title,
        icon,
        group: `Settings › Security · Turn on ${enableInSecurity}`,
        target: enableInSecurity,
      });
      continue;
    }
    if (!children) {
      add({ id, title, group: group ?? "Admin", icon }, group);
      continue;
    }
    for (const child of children) {
      add({ ...child, group: title, icon }, title);
      const section = settingsSections.find((entry) => child.id === `/admin/settings/${entry.id}`);
      if (!section) continue;
      for (const [target, label] of Object.entries(settingTargets[section.id])) {
        add({ id: child.id, title: label, group: `${title} › ${child.title}`, icon, target }, child.title);
      }
    }
  }

  function rank({ title }: Result) {
    const text = normalize(title);
    return text === needle ? 0 : text.startsWith(needle) ? 1 : text.includes(needle) ? 2 : 3;
  }
  return results.sort((a, b) => rank(a) - rank(b));
}
