//! Host clocks for the policy layer.

use remuda_core::{Clock, WallClock};
use std::time::{Duration, Instant};

/// The host implementation of persistent Unix wall time.
pub struct SystemWallClock;

impl SystemWallClock {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemWallClock {
    fn default() -> Self {
        Self::new()
    }
}

impl WallClock for SystemWallClock {
    fn unix_seconds(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

/// The real clock. It lives here, not in `remuda-core`, because `Instant` is a
/// host facility and the policy layer receives a clock rather than reading one.
pub struct SystemClock {
    origin: Instant,
    instance_id_seed: u128,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
            instance_id_seed: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                ^ ((std::process::id() as u128) << 64),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn instance_id_seed(&self) -> u128 {
        self.instance_id_seed
    }
}

/// Comparable between the daemon and a local session host.
#[cfg(unix)]
pub(crate) fn monotonic_millis() -> std::io::Result<u64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes a timespec to the supplied pointer on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let time = unsafe { time.assume_init() };
    Ok((time.tv_sec as u64).saturating_mul(1000) + time.tv_nsec as u64 / 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_clock_moves_forward_on_its_own() {
        let clock = SystemClock::new();
        let first = clock.now();
        // Busy-wait rather than sleep: this asserts monotonicity, not duration.
        while clock.now() == first {}
        assert!(clock.now() > first);
    }
}
