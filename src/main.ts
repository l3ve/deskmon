import { getCurrentWindow } from "@tauri-apps/api/window";
import { mountAssistant } from "./assistant";
import { mountContentComparison } from "./contentComparison";
import { mountGlobalNotification } from "./notifications";
import { mountNotificationMessages } from "./notifications/messages";
import { mountPet } from "./pet";
import { mountRemember } from "./remember";
import { mountScreenshot } from "./screenshot";
import { mountSettings } from "./settings";

const root = document.querySelector<HTMLElement>("#app");

if (!root) {
  throw new Error("Deskmon root element is missing");
}

const currentWindow = getCurrentWindow();
const route =
  window.location.hash.replace("#", "").split("?", 1)[0] || currentWindow.label;

if (route === "settings") {
  mountSettings(root);
} else if (route === "assistant") {
  mountAssistant(root);
} else if (route === "content-comparison") {
  void mountContentComparison(root).catch(console.error);
} else if (route === "remember") {
  mountRemember(root);
} else if (route === "screenshot") {
  mountScreenshot(root);
} else if (route === "global-notification") {
  void mountGlobalNotification(root).catch(console.error);
} else if (route === "notification-messages") {
  void mountNotificationMessages(root).catch(console.error);
} else {
  mountPet(root);
}
