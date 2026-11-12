//! Integrity level of the current process token.
//!
//! Windows silently withholds low-level keyboard hook events from a process
//! that runs at a lower integrity level than the process producing the input.
//! The mixer uses this query to explain why keyboard capture is not working
//! instead of leaving the user with a dead volume knob.

use core::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Integrity level of a process token, as reported by Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrityLevel {
    /// Low integrity, typically a sandboxed or restricted process.
    Low,
    /// Medium integrity, the default for a normal user process.
    Medium,
    /// High integrity, typically an elevated ("Run as administrator") process.
    High,
    /// System integrity.
    System,
    /// The token could not be queried.
    Unknown,
}

impl IntegrityLevel {
    /// Human-readable label used in logs and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::System => "System",
            Self::Unknown => "Unknown",
        }
    }
}

/// Mandatory label RID for a low-integrity process.
const LOW_RID: u32 = 0x1000;
/// Mandatory label RID for a medium-integrity process.
const MEDIUM_RID: u32 = 0x2000;
/// Mandatory label RID for a high-integrity process.
const HIGH_RID: u32 = 0x3000;
/// Mandatory label RID for a system-integrity process.
const SYSTEM_RID: u32 = 0x4000;

/// Maps the last SID subauthority of a mandatory label to an integrity level.
///
/// Windows may use intermediate values inside a band (for example 0x2100), so
/// the mapping compares against the start of each known band.
fn level_from_rid(rid: u32) -> IntegrityLevel {
    if rid < LOW_RID {
        // Untrusted integrity sits below the low band; treat it as restricted
        // too, because keyboard hooks are equally unavailable there.
        IntegrityLevel::Low
    } else if rid < MEDIUM_RID {
        IntegrityLevel::Low
    } else if rid < HIGH_RID {
        IntegrityLevel::Medium
    } else if rid < SYSTEM_RID {
        IntegrityLevel::High
    } else {
        IntegrityLevel::System
    }
}

/// Returns the integrity level of the current process.
///
/// Any failure to open or query the process token yields
/// [`IntegrityLevel::Unknown`]; this function never panics.
pub fn integrity_level() -> IntegrityLevel {
    token_integrity_rid().map_or(IntegrityLevel::Unknown, level_from_rid)
}

/// Opens the current process token and reads its mandatory-label RID.
fn token_integrity_rid() -> Option<u32> {
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that is always valid in
    // this process; OpenProcessToken only writes to the provided HANDLE slot.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;

    let rid = query_token_integrity(token);

    // SAFETY: `token` was opened successfully above and is owned by this
    // function, so closing it here is correct and must happen exactly once.
    let _ = unsafe { CloseHandle(token) };
    rid
}

/// Reads the last SID subauthority of the token's mandatory integrity label.
fn query_token_integrity(token: HANDLE) -> Option<u32> {
    let mut needed = 0u32;
    // SAFETY: A null information buffer with zero length is the documented way
    // to ask GetTokenInformation for the required size. `needed` is writable.
    let _ = unsafe {
        GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed as *mut u32)
    };
    if needed == 0 {
        return None;
    }

    // Allocate in `usize` units so the buffer is aligned for the returned
    // TOKEN_MANDATORY_LABEL, which contains pointers.
    let word = core::mem::size_of::<usize>();
    let words = (needed as usize).div_ceil(word);
    let mut buffer = vec![0usize; words];

    // SAFETY: `buffer` is at least `needed` bytes and is suitably aligned. The
    // API writes at most `needed` bytes and updates `needed` with the size used.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            u32::try_from(buffer.len() * word).ok()?,
            &mut needed as *mut u32,
        )
    }
    .ok()?;

    // SAFETY: On success the buffer starts with a TOKEN_MANDATORY_LABEL whose
    // Label.Sid points into the same buffer.
    let label = unsafe { &*(buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
    if label.Label.Sid.is_invalid() {
        return None;
    }

    // SAFETY: Label.Sid is a valid SID supplied by the token query above.
    let count = unsafe { GetSidSubAuthorityCount(label.Label.Sid) };
    if count.is_null() {
        return None;
    }
    // SAFETY: `count` points into the valid SID and is readable.
    let subauthority_count = unsafe { *count };
    if subauthority_count == 0 {
        return None;
    }

    // SAFETY: The SID has `subauthority_count` subauthorities, so the last one
    // (index count - 1) exists and is readable.
    let rid = unsafe {
        GetSidSubAuthority(
            label.Label.Sid,
            u32::from(subauthority_count.saturating_sub(1)),
        )
    };
    if rid.is_null() {
        return None;
    }
    // SAFETY: `rid` points into the valid SID and is readable.
    Some(unsafe { *rid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rid_bands_map_to_the_expected_integrity_levels() {
        assert_eq!(level_from_rid(0x0000), IntegrityLevel::Low);
        assert_eq!(level_from_rid(LOW_RID), IntegrityLevel::Low);
        assert_eq!(level_from_rid(0x1FFF), IntegrityLevel::Low);
        assert_eq!(level_from_rid(MEDIUM_RID), IntegrityLevel::Medium);
        assert_eq!(level_from_rid(0x2FFF), IntegrityLevel::Medium);
        assert_eq!(level_from_rid(HIGH_RID), IntegrityLevel::High);
        assert_eq!(level_from_rid(0x3FFF), IntegrityLevel::High);
        assert_eq!(level_from_rid(SYSTEM_RID), IntegrityLevel::System);
        assert_eq!(level_from_rid(0x5000), IntegrityLevel::System);
    }

    #[test]
    fn current_process_integrity_is_known() {
        // A normal test runner reports Medium or High. A sandboxed runner may
        // legitimately report Low; only an unreadable token is a failure.
        let level = integrity_level();
        assert_ne!(
            level,
            IntegrityLevel::Unknown,
            "the current process token should be queryable"
        );
        assert!(
            matches!(
                level,
                IntegrityLevel::Low
                    | IntegrityLevel::Medium
                    | IntegrityLevel::High
                    | IntegrityLevel::System
            ),
            "unexpected integrity level {level:?}"
        );
    }
}
