// Small charts drawn as plain SVG and HTML: a meter (used of total), a donut (parts of a whole), a line chart over
// time, and horizontal bars. No chart library: these four cover the overview, and their colours and sizes come from
// the stylesheet's variables like everything else.

import { For, Show, createSignal, onSettled } from "solid-js";

/** One bar: how much of a total is used. Past the total, the bar turns to the danger colour. */
export function Meter(props: { value: number; max: number | undefined; label: string; detail: string }) {
  const fraction = () => (props.max ? Math.min(props.value / props.max, 1) : 0);
  const over = () => props.max !== undefined && props.value > props.max;
  return (
    <div class="meter">
      <div class="meter-text">
        <span>{props.label}</span>
        <span class="muted">{props.detail}</span>
      </div>
      <div
        class="meter-track"
        role="meter"
        aria-valuenow={props.value}
        aria-valuemax={props.max}
        aria-label={props.label}
      >
        <div class={["meter-fill", { over: over() }]} style={{ width: `${fraction() * 100}%` }} />
      </div>
    </div>
  );
}

export interface Slice {
  label: string;
  value: number;
  /** A CSS colour, normally one of the chart variables. */
  color: string;
}

/** Parts of a whole as a ring, the total in the middle, and a legend. */
export function Donut(props: { slices: Slice[]; total: string; caption: string }) {
  const radius = 15.9155; // a circumference of 100, so a slice's dash length is its percentage
  const sum = () => props.slices.reduce((total, slice) => total + slice.value, 0);
  const arcs = () => {
    let offset = 25; // start at twelve o'clock
    return props.slices.map((slice) => {
      const length = sum() === 0 ? 0 : (slice.value / sum()) * 100;
      const arc = { ...slice, length, offset };
      offset -= length;
      return arc;
    });
  };
  return (
    <div class="donut">
      <svg viewBox="0 0 42 42" class="donut-ring" role="img" aria-label={props.caption}>
        <circle cx="21" cy="21" r={radius} class="donut-track" />
        <For each={arcs()} keyed={(arc) => arc.label}>
          {(arc) => (
            <Show when={arc().length > 0}>
              <circle
                cx="21"
                cy="21"
                r={radius}
                class="donut-slice"
                stroke={arc().color}
                stroke-dasharray={`${arc().length} ${100 - arc().length}`}
                stroke-dashoffset={arc().offset}
              />
            </Show>
          )}
        </For>
        <text x="21" y="21" class="donut-total">
          {props.total}
        </text>
        <text x="21" y="27" class="donut-caption">
          {props.caption}
        </text>
      </svg>
      <ul class="legend">
        <For each={props.slices} keyed={(slice) => slice.label}>
          {(slice) => (
            <li>
              <span class="swatch" style={{ background: slice().color }} />
              <span>{slice().label}</span>
              <span class="muted">{slice().value}</span>
            </li>
          )}
        </For>
      </ul>
    </div>
  );
}

export interface Point {
  /** Milliseconds since the epoch. */
  t: number;
  v: number;
}

/** Margins of the plot inside a line chart, in pixels: room for the axis labels. */
const CHART = { height: 180, left: 52, right: 8, top: 8, bottom: 22 } as const;

/**
 * Values over the last `spanMs` milliseconds as a step line (a value holds until the next sample) with a filled area.
 * The y axis runs from 0 to `max` (or the largest value), with four grid lines.
 */
export function LineChart(props: {
  points: Point[];
  now: number;
  spanMs: number;
  max?: number;
  color: string;
  format: (value: number) => string;
  caption: string;
}) {
  // The chart is drawn at its real width (measured), so its text keeps the page's type size at any width.
  const [width, setWidth] = createSignal(600);
  let host: HTMLDivElement | undefined;
  onSettled(() => {
    if (host === undefined) return;
    const observer = new ResizeObserver(([entry]) => setWidth(Math.max(200, Math.round(entry.contentRect.width))));
    observer.observe(host);
    return () => observer.disconnect();
  });
  const plotWidth = () => width() - CHART.left - CHART.right;
  const plotHeight = CHART.height - CHART.top - CHART.bottom;
  const top = () => Math.max(props.max ?? 0, ...props.points.map((point) => point.v), 1);
  const x = (t: number) => CHART.left + ((t - (props.now - props.spanMs)) / props.spanMs) * plotWidth();
  const y = (v: number) => CHART.top + plotHeight - (v / top()) * plotHeight;
  const visible = () => props.points.filter((point) => point.t >= props.now - props.spanMs);
  const path = () => {
    const points = visible();
    if (points.length === 0) return "";
    // Hold the last value up to now, and start from the value in force at the left edge.
    const before = [...props.points].reverse().find((point) => point.t < props.now - props.spanMs);
    const start = before ?? points[0];
    let d = `M ${x(Math.max(start.t, props.now - props.spanMs))} ${y(start.v)}`;
    for (const point of points) d += ` H ${x(point.t)} V ${y(point.v)}`;
    return d + ` H ${x(props.now)}`;
  };
  const area = () => {
    const line = path();
    if (line === "") return "";
    const firstX = line.split(" ")[1];
    return `${line} V ${y(0)} H ${firstX} Z`;
  };
  const grid = () => [0, 1, 2, 3, 4].map((step) => (top() * step) / 4);
  const minutes = () => Math.round(props.spanMs / 60_000);

  return (
    <div class="line-chart" ref={(element) => (host = element)}>
      <svg
        viewBox={`0 0 ${width()} ${CHART.height}`}
        width={width()}
        height={CHART.height}
        role="img"
        aria-label={props.caption}
      >
        <For each={grid()}>
          {(value) => (
            <>
              <line x1={CHART.left} x2={width() - CHART.right} y1={y(value)} y2={y(value)} class="grid-line" />
              <text x={CHART.left - 6} y={y(value)} class="axis-label y">
                {props.format(value)}
              </text>
            </>
          )}
        </For>
        <text x={CHART.left} y={CHART.height - 6} class="axis-label">
          {minutes()} min ago
        </text>
        <text x={width() - CHART.right} y={CHART.height - 6} class="axis-label end">
          now
        </text>
        <path d={area()} fill={props.color} class="chart-area" />
        <path d={path()} stroke={props.color} class="chart-line" />
      </svg>
    </div>
  );
}

/** Horizontal bars, one per item, scaled to the largest. */
export function Bars(props: { items: { label: string; value: number; detail?: string }[]; color: string }) {
  const largest = () => Math.max(1, ...props.items.map((item) => item.value));
  return (
    <ul class="bars">
      <For each={props.items} keyed={(item) => item.label}>
        {(item) => (
          <li>
            <span class="bar-label">{item().label}</span>
            <span class="bar-track">
              <span
                class="bar-fill"
                style={{ width: `${(item().value / largest()) * 100}%`, background: props.color }}
              />
            </span>
            <span class="bar-value">{item().detail ?? item().value}</span>
          </li>
        )}
      </For>
    </ul>
  );
}
