import { clampBpm } from "./tempo.js";

export function bindControls(metronome, elements) {
  const { slider, bpmLabel } = elements;
  const show = (bpm) => {
    metronome.setBpm(bpm);
    slider.value = String(bpm);
    bpmLabel.textContent = String(bpm);
    localStorage.setItem("bpm", String(bpm));
  };
  slider.addEventListener("input", () => show(clampBpm(Number(slider.value))));
  show(clampBpm(Number(localStorage.getItem("bpm") ?? 100)));
}
