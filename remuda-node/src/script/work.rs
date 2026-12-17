//! Bounded off-loop work. Each caller supplies a separate service capacity.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, Receiver},
};

pub(super) struct Capacity {
    active: AtomicUsize,
    max: usize,
}

struct Slot(&'static Capacity);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Release);
    }
}

impl Capacity {
    pub const fn new(max: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            max,
        }
    }

    pub fn run<T: Send + 'static>(
        &'static self,
        name: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<Receiver<T>, String> {
        self.active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < self.max).then_some(active + 1)
            })
            .map_err(|_| format!("not_dispatched: {name} workers are busy"))?;
        let slot = Slot(self);
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let result = work();
                drop(slot);
                let _ = send.send(result);
            })
            .map_err(|error| format!("not_dispatched: {name} worker: {error}"))?;
        Ok(receive)
    }
}
