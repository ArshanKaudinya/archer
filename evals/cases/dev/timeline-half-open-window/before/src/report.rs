use crate::timeline::Timeline;

pub fn print_all(timeline: &Timeline) {
    for event in timeline.all() {
        println!("{} {}", event.at_ms, event.name);
    }
}
