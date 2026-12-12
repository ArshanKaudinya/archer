const DEFAULTS = { size: "A4", orientation: "portrait", margin: 10 };

const SIZES_MM = { A3: [297, 420], A4: [210, 297], Letter: [216, 279] };

export function pageOptions(opts = {}) {
  return {
    size: opts.size || DEFAULTS.size,
    orientation: opts.orientation || DEFAULTS.orientation,
    margin: opts.margin || DEFAULTS.margin,
  };
}

export function printableArea({ size, orientation, margin }) {
  const [width, height] = SIZES_MM[size];
  const [w, h] = orientation === "landscape" ? [height, width] : [width, height];
  return { width: w - 2 * margin, height: h - 2 * margin };
}
