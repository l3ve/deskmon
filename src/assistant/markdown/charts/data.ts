export const CHART_LANGUAGE = "deskmon-chart";

interface ChartDetails {
  title?: string;
  unit?: string;
}

export interface PieChart extends ChartDetails {
  type: "pie";
  slices: { label: string; value: number }[];
}

export interface LineChart extends ChartDetails {
  type: "line";
  labels: string[];
  series: { name: string; values: (number | null)[] }[];
}

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function label(value: unknown): value is string {
  return typeof value === "string" && value.trim().length > 0;
}

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

export function readChart(source: string): PieChart | LineChart | null {
  let data: unknown;
  try {
    data = JSON.parse(source);
  } catch {
    return null;
  }
  if (!record(data) || (data.title !== undefined && typeof data.title !== "string") || (data.unit !== undefined && typeof data.unit !== "string")) {
    return null;
  }
  const details = { title: data.title?.trim() || undefined, unit: data.unit?.trim() || undefined };
  if (data.type === "pie" && Array.isArray(data.slices)) {
    const slices = [];
    for (const slice of data.slices as unknown[]) {
      if (!record(slice) || !label(slice.label) || !finite(slice.value) || slice.value < 0) {
        return null;
      }
      slices.push({ label: slice.label, value: slice.value });
    }
    if (slices.some(slice => slice.value > 0)) {
      return { type: "pie", ...details, slices };
    }
  }
  if (data.type === "line" && Array.isArray(data.labels) && Array.isArray(data.series)) {
    const labels = data.labels as unknown[];
    if (!labels.length || !labels.every(label)) return null;
    const series = [];
    for (const item of data.series as unknown[]) {
      if (!record(item) || !label(item.name) || !Array.isArray(item.values)) return null;
      const values = item.values as unknown[];
      if (values.length !== labels.length || !values.every(value => value === null || finite(value))) return null;
      series.push({ name: item.name, values });
    }
    if (series.some(({ values }) => values.some(value => value !== null))) {
      return { type: "line", ...details, labels, series };
    }
  }
  return null;
}
