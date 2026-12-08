//! Desktop implementation of virtmach's time interrupt plus the per-frame gate that makes its
//! waits and the tick non-blocking - same contract as nodem-nrf9151's time.rs, with the wall
//! clock instead of the uptime for get_time / get_date.
//!
//! Waits never block the client: wait_for/wait_until store a wake time and pause the vm, the
//! gate (installed as Env::vm_gate) then skips the vm until that time has passed, and the
//! client does not run frames meanwhile. The tick is the frame period itself, see `period_ms`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use nodem_rs::virtmach::{self, Runtime, RuntimeError, VMAtom, VirtMach, interrupts::SoftInterrupt};

/// Tick while the program has not set one (~60 Hz), also used for a tick of 0.
pub const DEFAULT_TICK_MS: u32 = 17;

static TICK_MS: AtomicU32 = AtomicU32::new(DEFAULT_TICK_MS);
static WAKE_AT: AtomicU32 = AtomicU32::new(0);
static TICK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOLDING: AtomicBool = AtomicBool::new(false);
static LAST_UNTIL: AtomicU32 = AtomicU32::new(0);

pub const INDEX: usize = virtmach::interrupts::time::INDEX as usize;

/// Milliseconds since the first call, wrapping after ~49 days; compared wrapping.
fn now() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

fn reached(deadline: u32) -> bool {
    now().wrapping_sub(deadline) as i32 >= 0
}

pub struct Time;

/// Interval from the (seconds, milliseconds) arguments, None if either is negative.
fn interval(vm: &mut VirtMach, op: VMAtom) -> Option<u32> {
    let (seconds, milliseconds) = (vm.stack_pop(), vm.stack_pop());
    if seconds < 0 || milliseconds < 0 {
        vm.error = RuntimeError::InterruptError(virtmach::interrupts::time::NAME, op, virtmach::msg::INTERVAL);
        return None;
    }
    Some(seconds as u32 * 1000 + milliseconds as u32)
}

fn sleep_until(vm: &mut VirtMach, deadline: u32) {
    WAKE_AT.store(deadline, Relaxed);
    HOLDING.store(true, Relaxed);
    vm.pause();
}

/// Local time of day is not available without a time zone database: UTC, like the firmware's
/// uptime clock has no zone either.
fn utc() -> (u64, u32) {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_secs(), d.subsec_millis())
}

/// (year, month, day) of a unix day number, proleptic Gregorian (Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (month <= 2) as i64, month, day)
}

impl SoftInterrupt for Time {
    fn name(&self) -> &str {
        virtmach::interrupts::time::NAME
    }

    fn call(&mut self, vm: &mut VirtMach) {
        let op = vm.stack_pop();
        match op {
            0 => {
                if let Some(ms) = interval(vm, op) {
                    sleep_until(vm, now().wrapping_add(ms));
                }
            }
            1 => {
                let Some(ms) = interval(vm, op) else { return };
                let deadline = LAST_UNTIL.load(Relaxed).wrapping_add(ms);
                if reached(deadline) {
                    // too late: no catching up, the next interval counts from now
                    LAST_UNTIL.store(now(), Relaxed);
                    vm.stack_push(0);
                } else {
                    LAST_UNTIL.store(deadline, Relaxed);
                    vm.stack_push(1);
                    sleep_until(vm, deadline);
                }
            }
            3 => {
                if let Some(ms) = interval(vm, op) {
                    TICK_MS.store(if ms == 0 { DEFAULT_TICK_MS } else { ms }, Relaxed);
                }
            }
            10 => {
                let (secs, ms) = utc();
                vm.stack_push((secs / 3600 % 24) as VMAtom);
                vm.stack_push((secs / 60 % 60) as VMAtom);
                vm.stack_push((secs % 60) as VMAtom);
                vm.stack_push(ms as VMAtom);
            }
            11 => {
                let (year, month, day) = civil((utc().0 / 86_400) as i64);
                vm.stack_push(year as VMAtom);
                vm.stack_push(month as VMAtom);
                vm.stack_push(day as VMAtom);
            }
            _ => vm.error = RuntimeError::UnimplementedInterruptFunc(virtmach::interrupts::time::NAME, op),
        }
    }
}

/// Env::vm_gate: false while a wait is still running.
pub fn gate(vm: &VirtMach) -> bool {
    if vm.cycle_cnt == 0 {
        // fresh program: no tick, waits count from now
        TICK_MS.store(DEFAULT_TICK_MS, Relaxed);
        HOLDING.store(false, Relaxed);
        LAST_UNTIL.store(now(), Relaxed);
    }
    TICK_ACTIVE.store(vm.state == Runtime::Hlt || vm.state == Runtime::Run, Relaxed);
    if !HOLDING.load(Relaxed) {
        return true;
    }
    if reached(WAKE_AT.load(Relaxed)) {
        HOLDING.store(false, Relaxed);
        true
    } else {
        false
    }
}

/// Period of the next frame in ms: the program's tick, DEFAULT_TICK_MS if it set none or has
/// stopped. While the program waits there is nothing to run and nothing that changes on the
/// screen, so the next frame is the one the wait ends with.
pub fn period_ms() -> u32 {
    let tick = TICK_MS.load(Relaxed);
    if !TICK_ACTIVE.load(Relaxed) {
        return DEFAULT_TICK_MS;
    }
    if HOLDING.load(Relaxed) {
        let left = WAKE_AT.load(Relaxed).wrapping_sub(now()) as i32;
        return left.max(1) as u32;
    }
    tick
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_wait_for_the_wake_time_of_a_wait() {
        // a running program with the default tick
        TICK_MS.store(DEFAULT_TICK_MS, Relaxed);
        TICK_ACTIVE.store(true, Relaxed);
        HOLDING.store(false, Relaxed);
        assert_eq!(period_ms(), DEFAULT_TICK_MS, "no wait: one frame per tick");

        // waiting 250 ms: the next frame is the one the wait ends with, not one per tick
        WAKE_AT.store(now().wrapping_add(250), Relaxed);
        HOLDING.store(true, Relaxed);
        let period = period_ms();
        assert!((200..=250).contains(&period), "{period}");

        // past the wake time: at once
        WAKE_AT.store(now().wrapping_sub(5), Relaxed);
        assert_eq!(period_ms(), 1);

        // a program that has stopped is not waiting for anything
        TICK_ACTIVE.store(false, Relaxed);
        assert_eq!(period_ms(), DEFAULT_TICK_MS);
        HOLDING.store(false, Relaxed);
    }
}
