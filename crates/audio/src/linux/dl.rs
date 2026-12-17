//! Minimal run-time loading of shared libraries. Libraries stay loaded for the life of the
//! process (never `dlclose`d), so symbols taken from them stay valid.

use std::ffi::{c_void, CStr, CString};

/// A loaded shared library.
pub(crate) struct Library {
    handle: *mut c_void,
}

// SAFETY: a dlopen handle is a process-wide token; dlsym on it is thread safe.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

impl Library {
    /// Opens the first of `sonames` that loads.
    pub(crate) fn open(sonames: &[&str]) -> Option<Library> {
        sonames.iter().find_map(|name| {
            let name = CString::new(*name).ok()?;
            // SAFETY: valid NUL-terminated name; RTLD_NOW resolves everything up front so a
            // broken library fails here, not at a later call.
            let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            (!handle.is_null()).then_some(Library { handle })
        })
    }

    /// Looks up `name` (NUL-terminated) as a value of type `T`.
    ///
    /// # Safety
    /// `T` must be a function pointer type matching the symbol's real C signature.
    pub(crate) unsafe fn get<T: Copy>(&self, name: &CStr) -> Option<T> {
        debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        // SAFETY: valid handle and name.
        let sym = unsafe { libc::dlsym(self.handle, name.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: the caller guarantees `T` is a pointer-sized function pointer of the right type.
        Some(unsafe { core::mem::transmute_copy::<*mut c_void, T>(&sym) })
    }
}
