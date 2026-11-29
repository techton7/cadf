//! Uniform C-ABI status codes, thread-local error storage, and panic-catching guard.

use std::cell::RefCell;
use std::ffi::{c_char, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

use cadf::Error as CadfError;
use cadf_adapter::AdapterError;

/// Status code returned by CADF C-ABI functions.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CadfStatus {
    /// Operation succeeded (`0`).
    CadfOk = 0,
    /// A required pointer argument was `NULL` (`-1`).
    CadfErrNullPointer = -1,
    /// An argument value was invalid or out of range (`-2`).
    CadfErrInvalidArg = -2,
    /// Struct size or ABI version did not match the compiled library (`-3`).
    CadfErrAbiMismatch = -3,
    /// File system or stream I/O error (`-4`).
    CadfErrIo = -4,
    /// Malformed, corrupt, or invalid CADF data (`-5`).
    CadfErrFormat = -5,
    /// Resource limit, memory allocation, or CPU work budget exceeded (`-6`).
    CadfErrBudget = -6,
    /// Operation was cooperatively cancelled (`-7`).
    CadfErrCancelled = -7,
    /// Feature, codec, version, or required extension is unsupported (`-8`).
    CadfErrUnsupported = -8,
    /// A Rust panic was caught at the FFI boundary (`-99`).
    CadfErrPanic = -99,
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

/// Internal error type returned inside `ffi_guard!` blocks.
#[derive(Debug)]
pub(crate) struct FfiError {
    pub(crate) status: CadfStatus,
    pub(crate) message: String,
}

impl FfiError {
    pub(crate) fn new(status: CadfStatus, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub(crate) fn null_ptr(name: &str) -> Self {
        Self::new(
            CadfStatus::CadfErrNullPointer,
            format!("null pointer argument: {name}"),
        )
    }

    pub(crate) fn invalid_arg(msg: impl Into<String>) -> Self {
        Self::new(CadfStatus::CadfErrInvalidArg, msg)
    }

    pub(crate) fn abi_mismatch(type_name: &str, expected: usize, actual: usize) -> Self {
        Self::new(
            CadfStatus::CadfErrAbiMismatch,
            format!("ABI mismatch for {type_name}: expected struct_size={expected}, got {actual}"),
        )
    }
}

impl From<CadfError> for FfiError {
    fn from(err: CadfError) -> Self {
        let status = match &err {
            CadfError::Io(_) => CadfStatus::CadfErrIo,
            CadfError::BudgetExceeded { .. } | CadfError::OutOfMemory { .. } => {
                CadfStatus::CadfErrBudget
            }
            CadfError::Cancelled => CadfStatus::CadfErrCancelled,
            CadfError::UnsupportedVersion(_)
            | CadfError::UnsupportedCodec(_)
            | CadfError::UnsupportedRequiredExtension { .. } => CadfStatus::CadfErrUnsupported,
            CadfError::UnexpectedEof { .. }
            | CadfError::InvalidMagic(_)
            | CadfError::CorruptSuperblock(_)
            | CadfError::CorruptToc(_)
            | CadfError::ChecksumMismatch { .. }
            | CadfError::InvalidData(_)
            | CadfError::ToctouMismatch { .. }
            | CadfError::ChunkNotFound(_) => CadfStatus::CadfErrFormat,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

impl From<AdapterError> for FfiError {
    fn from(err: AdapterError) -> Self {
        let status = match &err {
            AdapterError::Cadf(inner) => return Self::from_cadf_ref(inner),
            AdapterError::Cancelled => CadfStatus::CadfErrCancelled,
            AdapterError::UnsupportedFeature { .. } => CadfStatus::CadfErrUnsupported,
            AdapterError::HostIo(_) => CadfStatus::CadfErrIo,
            AdapterError::CyclicBlockReference { .. }
            | AdapterError::SpaceIdConflict { .. }
            | AdapterError::DuplicateEntityId { .. }
            | AdapterError::InvalidGeometry { .. }
            | AdapterError::Other(_) => CadfStatus::CadfErrInvalidArg,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

impl FfiError {
    fn from_cadf_ref(err: &CadfError) -> Self {
        let status = match err {
            CadfError::Io(_) => CadfStatus::CadfErrIo,
            CadfError::BudgetExceeded { .. } | CadfError::OutOfMemory { .. } => {
                CadfStatus::CadfErrBudget
            }
            CadfError::Cancelled => CadfStatus::CadfErrCancelled,
            CadfError::UnsupportedVersion(_)
            | CadfError::UnsupportedCodec(_)
            | CadfError::UnsupportedRequiredExtension { .. } => CadfStatus::CadfErrUnsupported,
            CadfError::UnexpectedEof { .. }
            | CadfError::InvalidMagic(_)
            | CadfError::CorruptSuperblock(_)
            | CadfError::CorruptToc(_)
            | CadfError::ChecksumMismatch { .. }
            | CadfError::InvalidData(_)
            | CadfError::ToctouMismatch { .. }
            | CadfError::ChunkNotFound(_) => CadfStatus::CadfErrFormat,
        };
        Self {
            status,
            message: err.to_string(),
        }
    }
}

pub(crate) type FfiResult<T> = Result<T, FfiError>;

pub(crate) fn clear_last_error() {
    LAST_ERROR.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = CString::default();
        }
    });
}

pub(crate) fn set_last_error(message: &str) {
    let sanitized = message.replace('\0', " ");
    let cstr = CString::new(sanitized).unwrap_or_default();
    LAST_ERROR.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = cstr;
        }
    });
}

pub(crate) fn run_ffi_guard<F>(f: F) -> CadfStatus
where
    F: FnOnce() -> FfiResult<()>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            clear_last_error();
            CadfStatus::CadfOk
        }
        Ok(Err(err)) => {
            set_last_error(&err.message);
            err.status
        }
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                format!("rust panic caught at FFI boundary: {s}")
            } else if let Some(s) = payload.downcast_ref::<String>() {
                format!("rust panic caught at FFI boundary: {s}")
            } else {
                "rust panic caught at FFI boundary".to_string()
            };
            set_last_error(&msg);
            CadfStatus::CadfErrPanic
        }
    }
}

/// Wraps an `extern "C"` function returning [`CadfStatus`] in a panic-catching guard.
#[macro_export]
#[doc(hidden)]
macro_rules! ffi_guard {
    ($body:expr) => {
        $crate::error::run_ffi_guard(move || $body)
    };
}

/// Wraps an `extern "C"` function returning a non-status value in a panic-catching guard.
#[macro_export]
#[doc(hidden)]
macro_rules! ffi_guard_value {
    ($fallback:expr, $body:expr) => {
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(move || $body)) {
            Ok(v) => v,
            Err(_) => {
                $crate::error::set_last_error("rust panic caught at FFI boundary");
                $fallback
            }
        }
    };
}

/// Returns the thread-local NUL-terminated UTF-8 error message from the last FFI call.
///
/// Never returns `NULL`; returns an empty string `""` when the last call succeeded.
/// The returned pointer remains valid until the next FFI call on the same thread.
#[no_mangle]
pub extern "C" fn cadf_last_error_message() -> *const c_char {
    ffi_guard_value!(c"".as_ptr(), {
        LAST_ERROR.with(|slot| match slot.try_borrow() {
            Ok(guard) => guard.as_ptr(),
            Err(_) => c"".as_ptr(),
        })
    })
}

/// Triggers an intentional Rust panic inside the FFI guard for ABI testing.
///
/// Always returns `CADF_ERR_PANIC` and populates `cadf_last_error_message()` without
/// unwinding across the C ABI boundary.
#[no_mangle]
pub extern "C" fn cadf_internal_test_panic() -> CadfStatus {
    ffi_guard!({
        panic!("cadf_internal_test_panic triggered");
    })
}
