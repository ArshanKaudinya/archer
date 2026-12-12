use crate::timeline::Timeline;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

pub fn print_all(timeline: &Timeline) {
    for event in timeline.all() {
        println!("{} {}", event.at_ms, event.name);
    }
}

pub fn print_day(timeline: &Timeline, day_start_ms: u64) {
    for event in timeline.between(day_start_ms, day_start_ms.saturating_add(DAY_MS)) {
        println!("{} {}", event.at_ms, event.name);
    }
}
