import type { CountdownMinutesRange, CountdownPreferences } from "../countdown/types";
import { element } from "./dom";

export function createCountdownPanel(
  countdown: CountdownPreferences,
  range: CountdownMinutesRange,
  saveMinutes: (minutes: number) => void,
  reportError: (message: string) => void,
): HTMLElement {
  const panel = element("section", "settings-panel countdown-panel");
  const header = element("div", "panel-header");
  header.append(element("h2", "", "倒计时"));

  const label = "倒计时时长";
  const fields = element("div", "settings-fields");
  fields.append(
    numberField(label, countdown.minutes, range, (minutes) => {
      const error = validateTimerMinutes(minutes, range, label);
      if (error) {
        reportError(error);
        return;
      }
      saveMinutes(minutes);
    }),
  );

  panel.append(header, fields);
  return panel;
}

function numberField(
  label: string,
  value: number,
  range: CountdownMinutesRange,
  onChange: (value: number) => void,
): HTMLElement {
  const field = element("div", "field-row timer-field-row");
  field.append(element("span", "field-label", label), numberInput(value, label, range, onChange));
  return field;
}

function numberInput(
  value: number,
  label: string,
  range: CountdownMinutesRange,
  onChange: (value: number) => void,
): HTMLElement {
  const wrap = element("div", "timer-number-wrap");
  const control = element("div", "timer-number-control");
  const input = document.createElement("input");
  const stepper = element("div", "timer-stepper");
  const increment = element(
    "button",
    "timer-stepper-button timer-stepper-button-up",
  ) as HTMLButtonElement;
  const decrement = element(
    "button",
    "timer-stepper-button timer-stepper-button-down",
  ) as HTMLButtonElement;

  decrement.type = "button";
  decrement.title = `${label}减少 1 分钟`;
  decrement.setAttribute("aria-label", `${label}减少 1 分钟`);
  increment.type = "button";
  increment.title = `${label}增加 1 分钟`;
  increment.setAttribute("aria-label", `${label}增加 1 分钟`);

  input.className = "settings-number-input";
  input.type = "text";
  input.inputMode = "numeric";
  input.pattern = "[0-9]*";
  input.value = String(value);
  input.setAttribute("aria-label", label);

  const parseInput = (): number => {
    const raw = input.value.trim();
    return /^\d+$/.test(raw) ? Number(raw) : Number.NaN;
  };
  const clampMinutes = (minutes: number): number =>
    Math.min(range.max, Math.max(range.min, minutes));
  let stepping = false;
  const commitInput = (): void => {
    if (stepping) {
      return;
    }
    onChange(parseInput());
  };
  const step = (delta: number): void => {
    const current = parseInput();
    const next = clampMinutes((Number.isInteger(current) ? current : value) + delta);
    stepping = true;
    input.value = String(next);
    input.blur();
    stepping = false;
    onChange(next);
  };
  const keepFocusStable = (event: Event): void => {
    event.preventDefault();
  };

  decrement.addEventListener("pointerdown", keepFocusStable);
  increment.addEventListener("pointerdown", keepFocusStable);
  decrement.addEventListener("click", () => step(-1));
  increment.addEventListener("click", () => step(1));
  input.addEventListener("blur", commitInput);
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      commitInput();
      input.blur();
    }
    if (event.key === "Escape") {
      event.preventDefault();
      input.value = String(value);
      input.blur();
    }
  });

  stepper.append(increment, decrement);
  control.append(input, stepper);
  wrap.append(control, element("span", "timer-unit", "分钟"));
  return wrap;
}

function validateTimerMinutes(value: number, { min, max }: CountdownMinutesRange, label: string): string | null {
  if (!Number.isInteger(value) || value < min || value > max) {
    return `${label}需要在 ${min}-${max} 分钟之间`;
  }
  return null;
}
