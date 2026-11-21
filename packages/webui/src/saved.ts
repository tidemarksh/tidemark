// How the user left the screens, kept in this browser (localStorage) so a reload or a new tab starts the same way:
// the theme and the task history's open state and height. Only the layout, never data. Every tab of the site shares
// it, and a change in one tab reaches the others.

import { type Accessor, createSignal, onCleanup } from "solid-js";

const KEY = "tidemark.ui";

function readAll(): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(KEY) ?? "{}");
    return typeof parsed === "object" && parsed !== null ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** What can be saved: plain JSON values, never functions. */
type Saved = string | number | boolean | null;

/** A signal kept under `name`; a saved value that `valid` refuses (an older shape) counts as none. */
export function createSavedSignal<T extends Saved>(
  name: string,
  initial: T,
  valid: (value: unknown) => value is T,
): [Accessor<T>, (value: T) => void] {
  const stored = readAll()[name];
  const [value, setValue] = createSignal<T>((valid(stored) ? stored : initial) as Exclude<T, Function>);
  // Another tab changed it.
  const follow = (event: StorageEvent) => {
    if (event.key !== KEY) return;
    const changed = readAll()[name];
    setValue(() => (valid(changed) ? changed : initial));
  };
  window.addEventListener("storage", follow);
  onCleanup(() => window.removeEventListener("storage", follow));
  const save = (next: T) => {
    setValue(() => next);
    const all = readAll();
    all[name] = next;
    try {
      localStorage.setItem(KEY, JSON.stringify(all));
    } catch {
      // Storage full or refused: the change holds in this tab only.
    }
  };
  return [value, save];
}
