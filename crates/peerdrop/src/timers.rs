//! Timers on time while a transfer sends.

/// Has Windows wake this program to the millisecond, not each 15.6 ms.
///
/// QUIC's pacer forgets what it may send after 2 to 10 ms. Woken later, it sends
/// less than BBR asked for, and BBR takes that for the speed of the network and
/// asks for less again, down to some KB/s (#488).
pub(crate) struct FineTimers(());

impl FineTimers {
    pub(crate) fn hold() -> Self {
        #[cfg(windows)]
        windows::hold();
        Self(())
    }
}

#[cfg(windows)]
impl Drop for FineTimers {
    fn drop(&mut self) {
        windows::release();
    }
}

#[cfg(windows)]
mod windows {
    use std::sync::Mutex;

    use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION as IGNORE, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };

    const SIZE: u32 = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;

    struct Held {
        transfers: usize,
        /// Whether Windows decided, before this, when to ignore the request.
        ours: bool,
    }

    static HELD: Mutex<Held> = Mutex::new(Held {
        transfers: 0,
        ours: false,
    });

    pub(super) fn hold() {
        let mut held = crate::state::lock(&HELD);
        held.transfers += 1;
        if held.transfers == 1 {
            // SAFETY: takes a number.
            unsafe { timeBeginPeriod(1) };
            // Windows 11 ignores the request while the window is minimized.
            held.ours = change(|state| {
                let free = state.ControlMask & IGNORE == 0;
                state.ControlMask |= IGNORE;
                free
            });
        }
    }

    pub(super) fn release() {
        let mut held = crate::state::lock(&HELD);
        held.transfers -= 1;
        if held.transfers == 0 {
            if held.ours {
                change(|state| {
                    state.ControlMask &= !IGNORE;
                    true
                });
            }
            // SAFETY: takes a number, the same as in `hold`.
            unsafe { timeEndPeriod(1) };
        }
    }

    /// Writes back what `how` changed, unless it says no. Each write replaces
    /// every power setting of the app, so it begins from those there are. An
    /// older Windows refuses, and needs none of this.
    fn change(how: impl FnOnce(&mut PROCESS_POWER_THROTTLING_STATE) -> bool) -> bool {
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        // SAFETY: `state` is of the class and the size that the calls are told.
        unsafe {
            let (me, at) = (GetCurrentProcess(), &raw mut state);
            GetProcessInformation(me, ProcessPowerThrottling, at.cast(), SIZE) != 0
                && how(&mut state)
                && SetProcessInformation(me, ProcessPowerThrottling, at.cast(), SIZE) != 0
        }
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used)]
    mod tests {
        use windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_EXECUTION_SPEED as SPEED;

        use super::super::FineTimers;
        use super::*;

        fn masks() -> (u32, u32) {
            let mut masks = (0, 0);
            change(|state| {
                masks = (state.ControlMask, state.StateMask);
                false
            });
            masks
        }

        fn set(control: u32, state: u32) {
            assert!(change(|now| {
                (now.ControlMask, now.StateMask) = (control, state);
                true
            }));
        }

        /// One test, because all of it is about the one process.
        #[test]
        fn a_transfer_leaves_the_power_settings_of_the_app_as_they_were() {
            set(SPEED, SPEED);
            let (first, second) = (FineTimers::hold(), FineTimers::hold());
            assert_eq!(masks(), (SPEED | IGNORE, SPEED));
            drop(first);
            assert_eq!(masks(), (SPEED | IGNORE, SPEED), "one still sends");
            drop(second);
            assert_eq!(masks(), (SPEED, SPEED));
            // An app that decided this itself keeps its choice.
            set(IGNORE, IGNORE);
            drop(FineTimers::hold());
            assert_eq!(masks(), (IGNORE, IGNORE));
            set(0, 0);
            // Also when the transfer panics.
            std::thread::spawn(|| {
                let _timers = FineTimers::hold();
                std::panic::resume_unwind(Box::new(()));
            })
            .join()
            .unwrap_err();
            assert_eq!(masks(), (0, 0));
        }
    }
}
