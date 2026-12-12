import { pageOptions, printableArea } from "./layout.js";

export function readPrintForm(form) {
  const borderless = form.elements.borderless.checked;
  const options = pageOptions({
    size: form.elements.size.value,
    orientation: form.elements.orientation.value,
    margin: borderless ? 0 : Number(form.elements.margin.value),
  });
  return { ...options, area: printableArea(options) };
}
