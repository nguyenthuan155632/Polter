//! Small CoreFoundation readers for sample-buffer attachment dictionaries.

use std::ffi::c_void;

use objc2_core_foundation::CFArray;

type CFTypeId = usize;

extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFBooleanGetValue(boolean: *const c_void) -> u8;
    fn CFNumberGetValue(number: *const c_void, number_type: isize, value: *mut c_void) -> u8;
    fn CFGetTypeID(cf: *const c_void) -> CFTypeId;
    fn CFNumberGetTypeID() -> CFTypeId;
    fn CFBooleanGetTypeID() -> CFTypeId;
}

/// `kCFNumberSInt64Type`.
const CF_NUMBER_SINT64_TYPE: isize = 4;

/// Borrowed view of the first attachment dictionary of a sample buffer.
#[derive(Clone, Copy)]
pub(crate) struct AttachmentDict<'a> {
    dict: *const c_void,
    _array: &'a CFArray,
}

/// The first dictionary of an attachments array, if the array is not empty.
pub(crate) fn first_attachment(array: &CFArray) -> Option<AttachmentDict<'_>> {
    let raw = (array as *const CFArray).cast::<c_void>();
    // SAFETY: `raw` is a valid CFArray for the lifetime of `array`.
    let count = unsafe { CFArrayGetCount(raw) };
    if count <= 0 {
        return None;
    }
    // SAFETY: Index 0 is in bounds; the value is owned by the array, which outlives the view.
    let dict = unsafe { CFArrayGetValueAtIndex(raw, 0) };
    if dict.is_null() {
        return None;
    }
    Some(AttachmentDict {
        dict,
        _array: array,
    })
}

impl AttachmentDict<'_> {
    fn value(&self, key: *const c_void) -> *const c_void {
        // SAFETY: Sample attachment arrays hold CFDictionary values; the key is a CF object.
        unsafe { CFDictionaryGetValue(self.dict, key) }
    }

    /// Whether `key` is present.
    pub(crate) fn contains(&self, key: *const c_void) -> bool {
        !self.value(key).is_null()
    }

    /// Boolean value of `key`; `None` when absent or not a CFBoolean.
    pub(crate) fn bool_value(&self, key: *const c_void) -> Option<bool> {
        let value = self.value(key);
        if value.is_null() {
            return None;
        }
        // SAFETY: `value` is a live CF object owned by the dictionary.
        unsafe {
            if CFGetTypeID(value) != CFBooleanGetTypeID() {
                return None;
            }
            Some(CFBooleanGetValue(value) != 0)
        }
    }

    /// Integer value of `key`; `None` when absent or not a CFNumber.
    pub(crate) fn i64_value(&self, key: *const c_void) -> Option<i64> {
        let value = self.value(key);
        if value.is_null() {
            return None;
        }
        let mut out: i64 = 0;
        // SAFETY: `value` is a live CF object; `out` is a valid i64 destination.
        unsafe {
            if CFGetTypeID(value) != CFNumberGetTypeID() {
                return None;
            }
            if CFNumberGetValue(
                value,
                CF_NUMBER_SINT64_TYPE,
                (&mut out as *mut i64).cast::<c_void>(),
            ) == 0
            {
                return None;
            }
        }
        Some(out)
    }
}
