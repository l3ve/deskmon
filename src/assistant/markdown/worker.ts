/// <reference lib="webworker" />

import { parseMarkdown } from "./parser";

const worker = self as unknown as DedicatedWorkerGlobalScope;
worker.addEventListener("message", (event: MessageEvent<string>) => {
  try {
    worker.postMessage(parseMarkdown(event.data));
  } catch {
    // Keep the original text readable if the parser cannot handle an input.
    worker.postMessage(null);
  }
});
