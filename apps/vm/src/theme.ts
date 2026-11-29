// Light or dark. The user's choice is saved; until there is one, the system's setting is followed (and followed when
// it changes). index.html sets the same attribute before the page paints, so a reload never flashes the other theme.

import { createEffect, createSignal } from "solid-js";

import { createSavedSignal } from "./saved.ts";

export type Theme = "light" | "dark";

const isThemeOrNone = (value: unknown): value is Theme | null =>
  value === null || value === "light" || value === "dark";

export function createTheme(): { theme: () => Theme; toggle: () => void } {
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  const [system, setSystem] = createSignal<Theme>(media.matches ? "dark" : "light");
  media.addEventListener("change", (event) => setSystem(event.matches ? "dark" : "light"));
  const [chosen, setChosen] = createSavedSignal<Theme | null>("theme", null, isThemeOrNone);
  const theme = () => chosen() ?? system();
  createEffect(theme, (current) => {
    document.documentElement.dataset.theme = current;
  });
  return { theme, toggle: () => setChosen(theme() === "dark" ? "light" : "dark") };
}
