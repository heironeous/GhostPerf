use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::CoreMsg;
use crate::now_millis;

/// While idle, nothing is being measured (see the doc comment below), so
/// there's no need to wake up at `check_interval`'s precise cadence (15ms
/// by default — ~66 times/sec) just to check whether recording has
/// started. Polling this much more coarsely while idle was worth doing:
/// found during Phase 5's resource self-check, it was most of this
/// thread's idle CPU cost (see TODO.md).
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// When wall-clock time advances this much further than unbiased/active
/// interrupt time across a single sleep, the system suspended or hibernated
/// (rather than suffering a scheduler stall). Generous enough to ignore
/// ordinary NTP clock adjustments.
const SLEEP_GAP_THRESHOLD_MS: i64 = 5_000;

#[derive(Debug, Clone, Copy)]
struct ClockSample {
    /// Monotonic time spent while the OS was awake (excludes sleep/hibernate).
    active: Duration,
    /// Wall-clock milliseconds since Unix epoch.
    wall_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
struct DetectedEvent {
    ts: i64,
    kind: &'static str,
    value: f64,
    detail: Option<String>,
}

/// Reads an awake-only monotonic clock: on Windows `QueryUnbiasedInterruptTime`
/// pauses across sleep/hibernate/Modern Standby (unlike `Instant`/QPC, which
/// advances across resume). On Linux `Instant` (`CLOCK_MONOTONIC`) already
/// pauses across suspend.
fn active_clock(origin: Instant) -> Duration {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
        let mut ticks_100ns: u64 = 0;
        // SAFETY: passes a valid pointer to a local u64.
        if unsafe { QueryUnbiasedInterruptTime(&mut ticks_100ns) }.as_bool() {
            let nanos = u128::from(ticks_100ns) * 100;
            return Duration::new(
                (nanos / 1_000_000_000) as u64,
                (nanos % 1_000_000_000) as u32,
            );
        }
    }
    origin.elapsed()
}

fn sample_clock(origin: Instant) -> ClockSample {
    ClockSample {
        active: active_clock(origin),
        wall_ms: now_millis(),
    }
}

/// Pure classification of a single recording-active wakeup, split out for
/// deterministic unit testing of sleep/resume vs. real stalls and stall start
/// timestamping.
fn classify_wakeup(
    prev: ClockSample,
    curr: ClockSample,
    check_interval: Duration,
    threshold: Duration,
) -> Option<DetectedEvent> {
    let active_elapsed = curr.active.saturating_sub(prev.active);
    let active_ms = active_elapsed.as_millis() as i64;
    let wall_elapsed_ms = curr.wall_ms.saturating_sub(prev.wall_ms);
    let suspend_gap_ms = wall_elapsed_ms.saturating_sub(active_ms);

    if suspend_gap_ms >= SLEEP_GAP_THRESHOLD_MS {
        return Some(DetectedEvent {
            ts: prev.wall_ms,
            kind: "system_sleep",
            value: suspend_gap_ms as f64,
            detail: Some(format!(
                "System suspended for ~{:.1} s",
                suspend_gap_ms as f64 / 1000.0
            )),
        });
    }

    let overshoot = active_elapsed.saturating_sub(check_interval);
    if overshoot >= threshold {
        // Stamp when the stall began rather than when it ended so the chart
        // marker lines up with the onset of multi-second freezes.
        let started_ts = curr.wall_ms.saturating_sub(active_ms);
        return Some(DetectedEvent {
            ts: started_ts,
            kind: "stall",
            value: overshoot.as_secs_f64() * 1000.0,
            detail: None,
        });
    }

    None
}

/// Runs on a dedicated thread that does nothing but sleep for
/// `check_interval` and measure how late it actually woke up. A busy or
/// starved scheduler makes `thread::sleep` return later than requested;
/// anything beyond `threshold` is recorded as a stall event. Only emits
/// while a session is recording — a stall with nothing to attribute it to
/// isn't useful to store.
///
/// `timing` returns `(check_interval, threshold)` and is read again on every
/// wakeup, so a `reload` that changes either applies without restarting
/// this thread.
pub fn run(
    core_tx: Sender<CoreMsg>,
    recording_flag: Arc<AtomicBool>,
    timing: impl Fn() -> (Duration, Duration),
) {
    let origin = Instant::now();
    let mut last_wake = sample_clock(origin);
    loop {
        let (check_interval, threshold) = timing();
        // Read once before sleeping (to pick the sleep duration) and once
        // after (to see whether recording changed while we were asleep).
        // Only a sleep that was `recording` on both sides is a meaningful
        // `check_interval`-paced tick; if either side says otherwise —
        // idle throughout, or recording flipped either direction mid-sleep
        // — `last_wake` isn't a valid baseline for it (e.g. "just started
        // after an idle gap" would otherwise measure the whole gap as one
        // giant stall, the same bug `Sampler::prime` exists to avoid for
        // sample rates). Resync and wait for the next full interval.
        let recording_before = recording_flag.load(Ordering::SeqCst);
        std::thread::sleep(if recording_before {
            check_interval
        } else {
            IDLE_POLL_INTERVAL
        });
        let now = sample_clock(origin);
        let recording_after = recording_flag.load(Ordering::SeqCst);

        if !recording_before || !recording_after {
            last_wake = now;
            continue;
        }

        let prev = last_wake;
        last_wake = now;

        if let Some(ev) = classify_wakeup(prev, now, check_interval, threshold) {
            let event = CoreMsg::Event {
                ts: ev.ts,
                kind: ev.kind.to_string(),
                value: ev.value,
                detail: ev.detail,
            };
            if core_tx.send(event).is_err() {
                break; // core thread shut down
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn classify_wakeup_stamps_stall_at_start_not_end() {
        let prev = ClockSample {
            active: Duration::from_millis(10_000),
            wall_ms: 1_700_000_000_000,
        };
        // A real 2 s freeze: both active time and wall time advance by 2015 ms.
        let curr = ClockSample {
            active: Duration::from_millis(12_015),
            wall_ms: 1_700_000_002_015,
        };
        let ev = classify_wakeup(
            prev,
            curr,
            Duration::from_millis(15),
            Duration::from_millis(50),
        )
        .expect("expected a stall");
        assert_eq!(ev.kind, "stall");
        assert_eq!(ev.ts, 1_700_000_000_000);
        assert!((ev.value - 2000.0).abs() < 0.01);
    }

    #[test]
    fn classify_wakeup_records_system_sleep_instead_of_bogus_stall() {
        let prev = ClockSample {
            active: Duration::from_millis(10_000),
            wall_ms: 1_700_000_000_000,
        };
        // Laptop slept for 1 hour: active/unbiased clock only moved 20 ms,
        // while wall clock jumped by 3_600_020 ms.
        let curr = ClockSample {
            active: Duration::from_millis(10_020),
            wall_ms: 1_700_003_600_020,
        };
        let ev = classify_wakeup(
            prev,
            curr,
            Duration::from_millis(15),
            Duration::from_millis(50),
        )
        .expect("expected a system_sleep marker");
        assert_eq!(ev.kind, "system_sleep");
        assert_eq!(ev.ts, prev.wall_ms);
        assert!((ev.value - 3_600_000.0).abs() < 1.0);
        assert!(ev.detail.as_deref().unwrap_or("").contains("suspended"));
    }

    #[test]
    fn classify_wakeup_ignores_small_wall_clock_skew_and_backward_ntp_step() {
        let prev = ClockSample {
            active: Duration::from_millis(10_000),
            wall_ms: 1_700_000_000_000,
        };
        // Backward NTP step on a normal 15 ms tick: neither sleep nor stall.
        let backward = ClockSample {
            active: Duration::from_millis(10_015),
            wall_ms: 1_699_999_990_000,
        };
        assert_eq!(
            classify_wakeup(
                prev,
                backward,
                Duration::from_millis(15),
                Duration::from_millis(50),
            ),
            None
        );

        // Small forward NTP bump (1 s) below SLEEP_GAP_THRESHOLD_MS: not sleep.
        let small_bump = ClockSample {
            active: Duration::from_millis(10_015),
            wall_ms: 1_700_000_001_015,
        };
        assert_eq!(
            classify_wakeup(
                prev,
                small_bump,
                Duration::from_millis(15),
                Duration::from_millis(50),
            ),
            None
        );
    }

    #[test]
    fn flags_a_sleep_that_overshoots_the_threshold() {
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(true));
        let flag_clone = flag.clone();

        // A zero threshold means any measured wakeup (even dead on time)
        // qualifies, so this doesn't depend on actually observing scheduler
        // jitter within the test's time budget.
        let handle = std::thread::spawn(move || {
            run(tx, flag_clone, || {
                (Duration::from_millis(5), Duration::ZERO)
            });
        });

        let event = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected a stall event");
        match event {
            CoreMsg::Event { kind, value, .. } => {
                assert_eq!(kind, "stall");
                assert!(value >= 0.0);
            }
            _ => panic!("unexpected message"),
        }

        flag.store(false, Ordering::SeqCst);
        drop(handle); // detach; test process exit cleans up the sleeping thread
    }

    #[test]
    fn stays_silent_while_not_recording() {
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));

        std::thread::spawn(move || {
            run(tx, flag, || {
                (Duration::from_millis(1), Duration::from_millis(50))
            });
        });

        // Longer than IDLE_POLL_INTERVAL, so this actually exercises an
        // idle wakeup-and-skip, not just "the thread hadn't done anything
        // yet" — the two look the same from here (no event either way),
        // but only one tests what this is meant to test.
        assert!(rx
            .recv_timeout(IDLE_POLL_INTERVAL + Duration::from_millis(150))
            .is_err());
    }

    #[test]
    fn starting_to_record_after_an_idle_gap_is_not_itself_a_stall() {
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = flag.clone();

        // A threshold well under IDLE_POLL_INTERVAL: if the idle-to-
        // recording transition didn't reset the baseline, the first
        // measurement after flipping the flag would overshoot by close to
        // a full IDLE_POLL_INTERVAL and wrongly fire as a stall.
        std::thread::spawn(move || {
            run(tx, flag_clone, || {
                (Duration::from_millis(5), Duration::from_millis(20))
            });
        });

        // Let it settle into idle polling, then start "recording".
        std::thread::sleep(IDLE_POLL_INTERVAL * 2);
        flag.store(true, Ordering::SeqCst);

        // No stall for a while after the flip, even though the idle gap
        // just before it was much longer than the stall threshold.
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }
}
