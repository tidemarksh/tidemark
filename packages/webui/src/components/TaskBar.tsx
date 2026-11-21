import { For, Show, useContext } from "solid-js";

import { AppContext } from "../app.tsx";

export function TaskBar() {
  const app = useContext(AppContext);

  return (
    <Show when={app.tasks.length > 0} fallback={<span class="muted">No recent tasks</span>}>
      <ul class="tasks">
        <For each={app.tasks} keyed={(task) => task.id}>
          {(task) => (
            <li class={["task", task().state]}>
              <span class="task-title">{task().title}</span>
              <Show
                when={task().state === "running"}
                fallback={
                  <span class="task-state">{task().state === "done" ? "Done" : `Failed: ${task().detail}`}</span>
                }
              >
                <progress max={1} value={task().progress} />
                <span class="task-detail">{task().detail}</span>
              </Show>
            </li>
          )}
        </For>
      </ul>
    </Show>
  );
}
