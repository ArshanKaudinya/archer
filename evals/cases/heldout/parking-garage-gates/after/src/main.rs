mod garage;
mod sensor;

use std::sync::Arc;
use std::thread;

use garage::{Entry, Garage};

const SPACES: u32 = 120;
const ENTRY_GATES: [usize; 2] = [0, 1];
const EXIT_GATES: [usize; 2] = [2, 3];

fn main() {
    let garage = Arc::new(Garage::new(SPACES));
    let mut threads = Vec::new();
    for gate in ENTRY_GATES {
        let garage = Arc::clone(&garage);
        threads.push(thread::spawn(move || {
            while sensor::wait_for_car(gate).is_ok() {
                match garage.enter() {
                    Entry::Admitted => println!("gate {gate}: {} free", garage.free_spaces()),
                    Entry::Full => println!("gate {gate}: full"),
                }
            }
        }));
    }
    for gate in EXIT_GATES {
        let garage = Arc::clone(&garage);
        threads.push(thread::spawn(move || {
            while sensor::wait_for_car(gate).is_ok() {
                garage.leave();
            }
        }));
    }
    for thread in threads {
        let _ = thread.join();
    }
}
