import { pageOptions, printableArea } from "./layout.js";

export function readPrintForm(form) {
  const options = pageOptions({
    size: form.elements.size.value,
    orientation: form.elements.orientation.value,
  });
  return { ...options, area: printableArea(options) };
}
