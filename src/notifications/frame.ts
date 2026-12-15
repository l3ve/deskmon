export const svgNamespace = "http://www.w3.org/2000/svg";

export function drawFrame(polygon: SVGPolygonElement, width: number, height: number, inset: number): number[][] {
  const x = inset;
  const y = inset;
  const right = width - inset;
  const bottom = height - inset;
  const outline = [
    [x + 8, y], [right - 6, y], [right, y + 6], [right, bottom - 8],
    [right - 3, bottom - 8], [right - 3, bottom - 4], [right - 7, bottom - 4], [right - 7, bottom],
    [x + 6, bottom], [x, bottom - 6], [x, y + 8], [x + 3, y + 8],
    [x + 3, y + 4], [x + 7, y + 4], [x + 7, y],
  ];
  polygon.setAttribute("points", outline.map(point => point.join(",")).join(" "));
  return outline;
}
