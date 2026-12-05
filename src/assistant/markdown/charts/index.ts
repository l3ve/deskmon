import { readChart } from "./data";
import { renderLine } from "./line";
import { renderPie } from "./pie";
import { chartDetails } from "./plot";
import "./styles.css";

export function renderReplyChart(document: Document, source: string): HTMLElement {
  const chart = readChart(source);
  if (!chart) {
    const fallback = document.createElement("p");
    fallback.className = "assistant-chart-fallback";
    fallback.dataset.markdownControl = "";
    fallback.textContent = "图表无法显示";
    return fallback;
  }

  const figure = document.createElement("figure");
  figure.className = "assistant-chart";
  figure.dataset.markdownControl = "";
  figure.setAttribute("aria-label", chart.title ?? (chart.type === "pie" ? "饼图" : "折线图"));
  if (chart.title) {
    const title = document.createElement("figcaption");
    title.textContent = chart.title;
    figure.append(title);
  }
  const details = chartDetails(document);
  const plot = chart.type === "pie"
    ? renderPie(document, chart, details.inspect)
    : renderLine(document, chart, details.inspect);
  figure.append(plot, details.panel);
  return figure;
}
