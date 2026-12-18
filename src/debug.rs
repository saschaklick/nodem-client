//! The state of the VM debugger: whether the program is held, stepped or runs to its next halt.
//!
//! The debugger window (`debug_view`) only asks for these (`Action`); the device applies them
//! around every frame (`begin_frame` / `end_frame`) and `gate` is what holds the vm back while it
//! is paused. Without a debugger window nothing here has any effect.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use nodem_rs::virtmach::{Runtime, VirtMach};

/// Instructions the vm runs in a frame.
const FRAME_OPS: usize = 1024;
/// Lines of the disassembly that the dump shows, the first one is the header.
const DISASSEMBLY_LINES: usize = 8;

/// A debugger window is open.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static STEP: AtomicBool = AtomicBool::new(false);
static TO_HALT: AtomicBool = AtomicBool::new(false);
/// The vm does not run in this frame.
static HOLD: AtomicBool = AtomicBool::new(false);
/// The vm runs one instruction in this frame, whatever it waits for.
static STEPPING: AtomicBool = AtomicBool::new(false);
static RESET: AtomicBool = AtomicBool::new(false);

/// What a button of the debugger asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Run or pause.
    Toggle,
    /// One instruction.
    Step,
    /// Run until the program halts (ends the frame, waits, ends or fails).
    ToHalt,
    /// Start the program again from its beginning.
    Reset,
}

/// A debugger window is open, or not any more: nothing is held without one.
pub fn set_active(on: bool) {
    ACTIVE.store(on, Relaxed);
    if !on {
        for flag in [&PAUSED, &STEP, &TO_HALT, &HOLD, &STEPPING, &RESET] {
            flag.store(false, Relaxed);
        }
    }
}

pub fn paused() -> bool {
    PAUSED.load(Relaxed)
}

/// What a button asked for; applied by the next frame.
pub fn request(action: Action) {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    match action {
        Action::Toggle => {
            TO_HALT.store(false, Relaxed);
            PAUSED.fetch_xor(true, Relaxed);
        }
        Action::Step => {
            TO_HALT.store(false, Relaxed);
            PAUSED.store(true, Relaxed);
            STEP.store(true, Relaxed);
        }
        Action::ToHalt => {
            PAUSED.store(false, Relaxed);
            TO_HALT.store(true, Relaxed);
        }
        Action::Reset => RESET.store(true, Relaxed),
    }
}

/// Before a frame: what it does with the vm. Returns the most instructions the vm may run.
pub fn begin_frame(vm: &mut VirtMach) -> usize {
    HOLD.store(false, Relaxed);
    STEPPING.store(false, Relaxed);
    if !ACTIVE.load(Relaxed) {
        return FRAME_OPS;
    }
    if RESET.swap(false, Relaxed) {
        restart(vm);
    }
    if STEP.swap(false, Relaxed) {
        STEPPING.store(true, Relaxed);
        return 1;
    }
    if PAUSED.load(Relaxed) {
        HOLD.store(true, Relaxed);
    }
    FRAME_OPS
}

/// After a frame: a run to the next halt is over once the vm is no longer running.
pub fn end_frame(vm: &VirtMach) {
    if ACTIVE.load(Relaxed) && TO_HALT.load(Relaxed) && vm.state != Runtime::Run {
        TO_HALT.store(false, Relaxed);
        PAUSED.store(true, Relaxed);
    }
}

/// `Env::vm_gate`: false while the debugger holds the vm, else what the time interrupt says.
pub fn gate(vm: &VirtMach) -> bool {
    if HOLD.load(Relaxed) {
        return false;
    }
    // a step goes through a wait (the time gate would hold it), the program is not at a halt anyway
    STEPPING.load(Relaxed) || crate::time::gate(vm)
}

/// The program from its first instruction, with what it had in its registers and memory cleared.
fn restart(vm: &mut VirtMach) {
    let mut code = String::new();
    let _ = vm.disassemble(&mut code);
    vm.reset();
    // a program that is loaded waits for the next run; without one there is nothing to run
    if !code.is_empty() {
        vm.state = Runtime::Hlt;
    }
}

/// What the debugger window shows of `vm`: the dashboard of virtmach (state, registers, memory and
/// the next instructions), in capitals like the font of nodem has them.
pub fn dump(vm: &VirtMach) -> String {
    let mut text = String::new();
    vm.write_dashboard(&mut text, 0b111, DISASSEMBLY_LINES);
    text.to_ascii_uppercase()
}

/// What went wrong while the vm is in its error state, in capitals like the dump.
pub fn error_text(vm: &VirtMach) -> Option<String> {
    (vm.state == Runtime::Err).then(|| format!("{:?}", vm.error).to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    // the flags are global: one test at a time
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn an_error_is_there_only_in_the_error_state() {
        let mut vm = VirtMach::new();
        assert_eq!(error_text(&vm), None);
        vm.set_error("boom");
        assert!(error_text(&vm).is_some_and(|e| e.contains("BOOM")));
    }

    #[test]
    fn nothing_is_held_without_a_debugger() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_active(false);
        request(Action::Toggle);
        assert!(!paused());
        let mut vm = VirtMach::new();
        assert_eq!(begin_frame(&mut vm), FRAME_OPS);
        assert!(!HOLD.load(Relaxed));
    }

    #[test]
    fn pause_step_and_run_to_halt() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_active(true);
        let mut vm = VirtMach::new();
        request(Action::Toggle);
        assert!(paused());
        assert_eq!(begin_frame(&mut vm), FRAME_OPS);
        assert!(HOLD.load(Relaxed), "paused: the frame holds the vm");

        request(Action::Step);
        assert_eq!(begin_frame(&mut vm), 1, "one instruction");
        assert!(!HOLD.load(Relaxed));
        assert!(paused(), "and paused again after it");
        assert!(gate_open_for_step());
        assert_eq!(begin_frame(&mut vm), FRAME_OPS);
        assert!(HOLD.load(Relaxed));

        request(Action::ToHalt);
        assert!(!paused());
        assert_eq!(begin_frame(&mut vm), FRAME_OPS);
        assert!(!HOLD.load(Relaxed));
        // the vm has no program: it is not running, so the run to the halt is over
        end_frame(&vm);
        assert!(paused());
        set_active(false);
        assert!(!paused(), "closing the debugger lets the program go");
    }

    fn gate_open_for_step() -> bool {
        // a step frame is not held
        !HOLD.load(Relaxed)
    }
}
