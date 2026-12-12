use std::fs;
use std::io;
use std::thread;
use std::time::Duration;

/// Blocks until the loop detector under `gate` reports a car.
pub fn wait_for_car(gate: usize) -> io::Result<()> {
    let path = format!("/sys/class/gpio/gpio{}/value", 20 + gate);
    loop {
        if fs::read_to_string(&path)?.trim() == "1" {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}
