export function createExternalLink(
  document: Document,
  value: string | undefined,
  open: (url: string) => void,
): HTMLAnchorElement | null {
  if (!value || !/^https?:\/\//i.test(value)) return null;
  let url: string;
  try {
    url = new URL(value).href;
  } catch {
    return null;
  }

  const link = document.createElement("a");
  link.href = url;
  link.addEventListener("click", event => {
    event.preventDefault();
    open(url);
  });
  link.addEventListener("auxclick", event => {
    event.preventDefault();
    if (event.button === 1) open(url);
  });
  return link;
}
