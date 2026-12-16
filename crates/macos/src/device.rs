//! What this machine is, as far as the device tiers care.

use core::ffi::CStr;
use std::ptr;

use highdive_core::tier::DeviceProfile;
use thiserror::Error;

/// Why the machine could not be profiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DeviceError {
    /// The kernel does not report a value this crate needs.
    #[error("the kernel does not report `{name}`")]
    Unavailable {
        /// The name that was asked for.
        name: &'static str,
    },
}

/// Reads this machine's memory and core counts from the kernel.
///
/// Apple silicon reports performance and efficiency cores separately. A Mac
/// that does not make the distinction has all its cores counted as
/// performance cores.
///
/// # Errors
///
/// Returns [`DeviceError::Unavailable`] if the kernel reports neither the
/// memory size nor any core count.
pub fn profile() -> Result<DeviceProfile, DeviceError> {
    let memory_bytes =
        read(c"hw.memsize").ok_or(DeviceError::Unavailable { name: "hw.memsize" })?;
    let (performance, efficiency) = if let Some(performance) = read(c"hw.perflevel0.physicalcpu") {
        (performance, read(c"hw.perflevel1.physicalcpu").unwrap_or(0))
    } else {
        let all = read(c"hw.physicalcpu").ok_or(DeviceError::Unavailable {
            name: "hw.physicalcpu",
        })?;
        (all, 0)
    };
    Ok(DeviceProfile {
        memory_bytes,
        performance_cores: u32::try_from(performance).unwrap_or(u32::MAX),
        efficiency_cores: u32::try_from(efficiency).unwrap_or(u32::MAX),
    })
}

/// Reads an integer the kernel reports under `name`, whether it is 32 or 64 bits wide.
fn read(name: &CStr) -> Option<u64> {
    let mut bytes = [0_u8; size_of::<u64>()];
    let mut length = bytes.len();
    // SAFETY: `name` is NUL-terminated, `bytes` is writable for `length`
    // bytes, and `length` tells the kernel exactly how large it is. No new
    // value is being set, so the last two arguments are null and zero.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            &raw mut length,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    match length {
        4 => {
            let [a, b, c, d, ..] = bytes;
            Some(u64::from(u32::from_ne_bytes([a, b, c, d])))
        }
        8 => Some(u64::from_ne_bytes(bytes)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_has_memory_and_cores() {
        let profile = profile().unwrap();
        assert!(
            profile.memory_bytes >= 1 << 30,
            "at least a gibibyte: {profile:?}"
        );
        assert!(profile.performance_cores >= 1, "{profile:?}");
        assert!(
            profile.performance_cores + profile.efficiency_cores <= 512,
            "{profile:?}"
        );
    }

    #[test]
    fn an_unknown_name_reads_as_absent() {
        assert_eq!(read(c"hw.highdive.does-not-exist"), None);
    }
}
