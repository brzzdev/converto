use std::sync::Mutex;
use std::thread;

pub fn cores() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

pub fn work_together<T: Send>(items: Vec<T>, at_once: usize, work: impl Fn(T) + Sync) {
    let workers = at_once.min(items.len());
    let waiting = Mutex::new(items.into_iter());
    let next = || {
        let mut waiting = waiting.lock().expect("taking the next one doesn't panic");
        waiting.next()
    };
    let work_through = || {
        while let Some(item) = next() {
            work(item);
        }
    };
    thread::scope(|scope| {
        // This thread works too, because starting one takes longer than reading a small file.
        for _ in 1..workers {
            scope.spawn(work_through);
        }
        work_through();
    });
}

/// Gives what each item becomes, in the order of the items.
pub fn map_together<T: Send, R: Send>(
    items: Vec<T>,
    at_once: usize,
    map: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let mapped = Mutex::new(Vec::with_capacity(items.len()));
    let items = items.into_iter().enumerate().collect();
    work_together(items, at_once, |(place, item)| {
        let result = map(item);
        let mut mapped = mapped.lock().expect("adding to a list doesn't panic");
        mapped.push((place, result));
    });
    let mut mapped = mapped.into_inner().expect("adding to a list doesn't panic");
    mapped.sort_unstable_by_key(|(place, _)| *place);
    mapped.into_iter().map(|(_, result)| result).collect()
}
