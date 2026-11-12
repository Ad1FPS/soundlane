//! Minimal RAII wrapper around COM initialization.

use windows::core::Error;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::error::Result;

/// Initializes COM in multithreaded mode for the lifetime of the guard.
///
/// The guard is intentionally small: it only manages the COM initialization
/// performed on the current thread. Dropping it balances a successful
/// `CoInitializeEx` call.
#[derive(Debug)]
pub struct ComGuard {
    /// Whether this guard owns a successful `CoInitializeEx` call that needs
    /// to be balanced by `CoUninitialize`.
    initialized: bool,
}

impl ComGuard {
    /// Initializes COM on the current thread using the multithreaded model.
    ///
    /// `S_FALSE` (COM was already initialized) and `RPC_E_CHANGED_MODE` (COM
    /// was already initialized with another threading model) are treated as
    /// success. In the latter case there is no initialization to balance.
    pub fn new() -> Result<Self> {
        // SAFETY: `pvreserved` is null as required, and `COINIT_MULTITHREADED`
        // is a valid threading model flag.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

        if hr == S_FALSE {
            return Ok(Self { initialized: true });
        }
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self { initialized: false });
        }
        if hr.is_err() {
            return Err(Error::from_hresult(hr).into());
        }

        Ok(Self { initialized: true })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: This balances the successful `CoInitializeEx` call made
            // by `ComGuard::new` on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}
