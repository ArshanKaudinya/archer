import { TapTempo, clampBpm } from "./tempo.js";

export function bindControls(metronome, elements) {
  const { slider, bpmLabel, tapButton } = elements;
  const show = (bpm) => {
    metronome.setBpm(bpm);
    slider.value = String(bpm);
    bpmLabel.textContent = String(bpm);
    localStorage.setItem("bpm", String(bpm));
  };
  const taps = new TapTempo();
  slider.addEventListener("input", () => show(clampBpm(Number(slider.value))));
  tapButton.addEventListener("pointerdown", () => {
    const bpm = taps.tap(performance.now());
    if (bpm !== null) show(bpm);
  });
  show(clampBpm(Number(localStorage.getItem("bpm") ?? 100)));
}
