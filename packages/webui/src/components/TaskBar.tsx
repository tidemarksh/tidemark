// The task history at the bottom of the management tab: a bar with the latest task, which opens into a table of all
// the tasks of this tab (newest first), as the "Recent tasks" panel of a hypervisor's console. While open, its top
// edge can be dragged (or moved with the arrow keys) to make the table taller or shorter.

import { For, Match, Show, Switch, createSignal, useContext } from "solid-js";

import { AppContext, type Task } from "../app.tsx";
import { formatDate } from "../format.ts";
import { CollapsedIcon, ExpandedIcon } from "../icons.ts";

/** The table's height: its header row and five rows at first; at least one row; at most what leaves the page room. */
const DEFAULT_ROWS = 5;
const PAGE_ROOM = 240;

function cssPixels(name: string): number {
  return Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue(name));
}

export function TaskBar() {
  const app = useContext(AppContext);
  const [open, setOpen] = createSignal(false);
  const rowHeight = () => cssPixels("--row-height");
  const headerHeight = () => cssPixels("--header-row-height");
  const [height, setHeight] = createSignal<number>();
  const shownHeight = () => height() ?? headerHeight() + DEFAULT_ROWS * rowHeight() + 1;
  const resize = (next: number) => {
    const largest = window.innerHeight - cssPixels("--bar-height") - cssPixels("--status-height") - PAGE_ROOM;
    setHeight(Math.round(Math.max(headerHeight() + rowHeight() + 1, Math.min(next, largest))));
  };

  const startDrag = (event: PointerEvent & { currentTarget: HTMLDivElement }) => {
    const handle = event.currentTarget;
    const startY = event.clientY;
    const startHeight = shownHeight();
    handle.setPointerCapture(event.pointerId);
    const move = (moved: PointerEvent) => resize(startHeight + startY - moved.clientY);
    const stop = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", stop);
      handle.removeEventListener("pointercancel", stop);
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", stop);
    handle.addEventListener("pointercancel", stop);
    event.preventDefault();
  };
  const running = () => app.tasks.filter((task) => task.state === "running").length;

  return (
    <>
      <Show when={open()}>
        <div
          class="taskbar-resize"
          role="separator"
          aria-orientation="horizontal"
          aria-label="Resize the task history"
          tabindex={0}
          onPointerDown={startDrag}
          onKeyDown={(event) => {
            if (event.key === "ArrowUp") resize(shownHeight() + rowHeight());
            else if (event.key === "ArrowDown") resize(shownHeight() - rowHeight());
            else return;
            event.preventDefault();
          }}
        />
      </Show>
      <div class="taskbar-header">
        <button
          type="button"
          class="disclosure"
          aria-expanded={open() ? "true" : "false"}
          onClick={() => setOpen((shown) => !shown)}
        >
          {open() ? <ExpandedIcon /> : <CollapsedIcon />}
          Tasks
        </button>
        <Show when={running() > 0}>
          <span class="task-count">{running()} running</span>
        </Show>
        <Show when={!open()}>
          <Show when={app.tasks[0]} fallback={<span class="muted small">No tasks yet</span>}>
            {(latest) => (
              <span class="taskbar-latest">
                <span>{latest().title}</span>
                <TaskStatus task={latest()} />
              </span>
            )}
          </Show>
        </Show>
      </div>
      <Show when={open()}>
        <div class="taskbar-body" style={{ height: `${shownHeight()}px` }}>
          <table class="grid">
            <thead>
              <tr>
                <th>Task</th>
                <th>Status</th>
                <th>Details</th>
                <th>Started</th>
                <th>Finished</th>
              </tr>
            </thead>
            <tbody>
              <For
                each={app.tasks}
                keyed={(task) => task.id}
                fallback={
                  <tr>
                    <td colspan={5} class="empty">
                      No tasks yet. Imports, creations and deletions show here.
                    </td>
                  </tr>
                }
              >
                {(task) => (
                  <tr>
                    <td>{task().title}</td>
                    <td>
                      <TaskStatus task={task()} />
                    </td>
                    <td class="muted">{task().detail || "-"}</td>
                    <td>{formatDate(task().startedAt)}</td>
                    <td>{formatDate(task().finishedAt)}</td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </div>
      </Show>
    </>
  );
}

function TaskStatus(props: { task: Task }) {
  return (
    <Switch>
      <Match when={props.task.state === "running"}>
        <span class="task-progress">
          <progress max={1} value={props.task.progress} />
          {props.task.progress === undefined ? "Running" : `${Math.round(props.task.progress * 100)}%`}
        </span>
      </Match>
      <Match when={props.task.state === "done"}>
        <span class="task-done">Done</span>
      </Match>
      <Match when={props.task.state === "failed"}>
        <span class="task-failed">Failed</span>
      </Match>
    </Switch>
  );
}
