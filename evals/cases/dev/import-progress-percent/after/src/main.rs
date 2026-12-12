mod progress;

use progress::Progress;

fn main() {
    let batches = [500_u64, 500, 500, 500];
    let mut progress = Progress::new(batches.iter().sum());
    for rows in batches {
        progress.advance(rows);
        println!("{}% imported", progress.percent());
    }
    println!("finished: {}", progress.is_finished());
}
