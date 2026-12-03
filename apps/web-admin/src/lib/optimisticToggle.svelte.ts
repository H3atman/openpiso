import { reportActionFailure, reportActionSuccess } from "./notifications";

/**
 * A shop-wide switch whose value a parent owns (Diagnostics Mode, Screen
 * Monitoring). While a write is in flight the switch shows the decision at
 * once; afterwards it falls back to the owner's value, which `publish` has
 * set to the server's answer on success. Outcomes are toasted under `label`.
 */
export function optimisticToggle(options: {
  label: string;
  /** The owner's current value; `null` while it is unknown. */
  current: () => boolean | null;
  /** Store the choice and return the stored value. */
  save: (enabled: boolean) => Promise<boolean>;
  /** Hand the stored value to its owner. */
  publish: (enabled: boolean) => void;
}) {
  let pending = $state<boolean | null>(null);
  let busy = $state(false);
  const value = () => pending ?? options.current();
  return {
    get value() {
      return value();
    },
    get busy() {
      return busy;
    },
    async set(enabled: boolean) {
      if (busy || value() === null) return;
      pending = enabled;
      busy = true;
      try {
        options.publish(await options.save(enabled));
        reportActionSuccess("save", options.label);
      } catch (caught) {
        reportActionFailure("save", options.label, caught);
      } finally {
        pending = null;
        busy = false;
      }
    },
  };
}
