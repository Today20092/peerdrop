//! What this process has used so far, for the benches that say so.
#![allow(dead_code)]

/// The processor time that this process has used, in seconds.
#[cfg(windows)]
pub fn cpu_time() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: all four are writable.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) };
    assert!(ok != 0, "no process times");
    let seconds = |t: &FILETIME| {
        let ticks = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        ticks as f64 / 1e7
    };
    seconds(kernel) + seconds(user)
}

#[cfg(unix)]
pub fn cpu_time() -> f64 {
    // SAFETY: every bit pattern is a valid timespec.
    let mut time: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `time` is writable.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    assert_eq!(ok, 0, "no process times");
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

/// The most memory this process ever held.
#[cfg(windows)]
pub fn peak_ram() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: every bit pattern is a valid PROCESS_MEMORY_COUNTERS.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&counters) as u32;
    // SAFETY: `counters` is writable and `size` is its size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    assert!(ok != 0, "no memory information");
    counters.PeakWorkingSetSize as u64
}

#[cfg(unix)]
pub fn peak_ram() -> u64 {
    // SAFETY: every bit pattern is a valid rusage.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is writable.
    assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) }, 0);
    // Apple counts bytes, the others KiB.
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    usage.ru_maxrss as u64 * unit
}
