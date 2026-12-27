//! Isolated OS memory telemetry & reclaim FFI module.
//!
//! This is the **only** module in the entire `rudmes` workspace permitted to
//! use `unsafe` (see `docs/04` §1.3). All FFI calls are read-only task queries
//! or best-effort allocator pressure-relief hints.

/// Returns the current process resident set size (RSS) in bytes, if available.
#[must_use]
pub fn current_rss_bytes() -> Option<u64> {
    platform::current_rss_bytes()
}

/// Returns the current process resident set size (RSS) in MiB, if available.
#[must_use]
pub fn current_rss_mb() -> Option<f64> {
    current_rss_bytes().map(|b| (b as f64) / (1024.0 * 1024.0))
}

/// Requests the OS allocator to release unused freed memory pages back to the OS,
/// returning the approximate bytes released where supported.
pub fn reclaim_os_memory() {
    let _ = reclaim_os_memory_bytes();
}

/// Forces `mimalloc` eager page decommit/purge plus system malloc-zone pressure relief.
#[must_use]
pub fn reclaim_os_memory_bytes() -> usize {
    // `mi_option_purge_decommits` = 5, `mi_option_purge_delay` = 15 (see libmimalloc-sys).
    mimalloc::option_set(5, 1);
    mimalloc::option_set(15, 0);
    mimalloc::collect(true);
    platform::reclaim_os_memory_bytes()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::c_void;
    use std::mem::{MaybeUninit, size_of};

    const MACH_TASK_BASIC_INFO: u32 = 20;
    const KERN_SUCCESS: i32 = 0;

    #[repr(C)]
    struct TimeValue {
        seconds: i32,
        microseconds: i32,
    }

    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: i32,
        suspend_count: i32,
    }

    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut c_void,
            task_info_out_cnt: *mut u32,
        ) -> i32;
        fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
    }

    pub fn current_rss_bytes() -> Option<u64> {
        let mut info = MaybeUninit::<MachTaskBasicInfo>::uninit();
        let mut count = (size_of::<MachTaskBasicInfo>() / size_of::<u32>()) as u32;

        // SAFETY: `mach_task_self()` returns the current task port with no
        // preconditions. `info` is validly aligned and sized for
        // `MACH_TASK_BASIC_INFO`, and `count` holds its exact size in `u32`
        // units per `<mach/task_info.h>`. We only call `assume_init` when
        // `task_info` returns `KERN_SUCCESS`.
        let status = unsafe {
            task_info(
                mach_task_self(),
                MACH_TASK_BASIC_INFO,
                info.as_mut_ptr().cast::<c_void>(),
                &mut count,
            )
        };

        if status == KERN_SUCCESS {
            // SAFETY: `task_info` returned `KERN_SUCCESS` and wrote the entire struct.
            let info = unsafe { info.assume_init() };
            Some(info.resident_size)
        } else {
            None
        }
    }

    pub fn reclaim_os_memory_bytes() -> usize {
        // SAFETY: Passing NULL for `zone` and `0` for `goal` is the documented
        // macOS `malloc_zone_pressure_relief` contract to purge all default zones.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub fn current_rss_bytes() -> Option<u64> {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(resident_pages.saturating_mul(4096))
    }

    pub fn reclaim_os_memory_bytes() -> usize {
        0
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    pub fn current_rss_bytes() -> Option<u64> {
        None
    }

    pub fn reclaim_os_memory_bytes() -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_reading_is_positive_on_macos_or_linux() {
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let mb = current_rss_mb().unwrap_or(0.0);
            assert!(mb > 0.5 && mb < 4096.0, "unexpected RSS: {mb} MB");
            reclaim_os_memory();
        }
    }
}
