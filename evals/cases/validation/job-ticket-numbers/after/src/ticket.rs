use std::sync::atomic::{AtomicU64, Ordering};

/// Hands out ticket numbers from 1, each of them once. Two printers' queues may share one.
#[derive(Debug, Default)]
pub struct Tickets {
    issued: AtomicU64,
}

impl Tickets {
    pub fn next(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::thread;

    use super::Tickets;

    #[test]
    fn threads_never_get_the_same_ticket() {
        let tickets = Tickets::default();

        let issued: Vec<u64> = thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| (0..1000).map(|_| tickets.next()).collect::<Vec<_>>()))
                .collect();
            workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
        });

        assert_eq!(issued.iter().collect::<HashSet<_>>().len(), 4000);
        assert_eq!(issued.iter().max(), Some(&4000));
    }
}
