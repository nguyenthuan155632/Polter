//! Accessibility (AXUIElement) and CoreFoundation calls the framework crates do not cover.

use objc2::rc::Retained;
use objc2_foundation::{NSString, NSURL};
use std::ffi::c_void;

type CFTypeRef = *const c_void;
type CFTypeID = usize;
type AXError = i32;

const AX_SUCCESS: AXError = 0;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout_seconds: f32) -> AXError;
    fn AXUIElementCopyElementAtPosition(
        application: CFTypeRef,
        x: f32,
        y: f32,
        element: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut libc::pid_t) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementGetTypeID() -> CFTypeID;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFURLGetTypeID() -> CFTypeID;
}

/// Seconds each AX call may wait for the target app.
pub(crate) const AX_MESSAGING_TIMEOUT_SECONDS: f32 = 0.15;

/// Whether this process is trusted for Accessibility.
pub(crate) fn is_process_trusted() -> bool {
    // SAFETY: no arguments; returns a Boolean.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// An owned CoreFoundation reference, released on drop.
struct CfRef(CFTypeRef);

impl Drop for CfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a +1 reference this wrapper owns.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Value of an AX attribute, reduced to the types the probe looks at.
pub(crate) enum AxValue {
    Url(Retained<NSURL>),
    Text(String),
    Element(AxElement),
    Other,
}

/// An owned AXUIElement.
pub(crate) struct AxElement(CfRef);

fn cf_string(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

impl AxElement {
    /// The system-wide element, with the probe's messaging timeout.
    pub(crate) fn system_wide() -> Option<AxElement> {
        // SAFETY: returns a +1 AXUIElementRef or NULL.
        let raw = unsafe { AXUIElementCreateSystemWide() };
        if raw.is_null() {
            return None;
        }
        let el = AxElement(CfRef(raw));
        el.set_timeout();
        Some(el)
    }

    /// Another owned reference to the same element.
    pub(crate) fn retained(&self) -> AxElement {
        // SAFETY: `self.0 .0` is a live CF object; CFRetain returns it with +1.
        AxElement(CfRef(unsafe { CFRetain(self.0 .0) }))
    }

    fn set_timeout(&self) {
        // SAFETY: `self.0 .0` is a live AXUIElementRef.
        unsafe { AXUIElementSetMessagingTimeout(self.0 .0, AX_MESSAGING_TIMEOUT_SECONDS) };
    }

    /// Hit-tests screen point `(x, y)` (top-left origin).
    pub(crate) fn element_at(&self, x: f32, y: f32) -> Option<AxElement> {
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: valid element and out-pointer; on success `out` is a +1 reference.
        let err = unsafe { AXUIElementCopyElementAtPosition(self.0 .0, x, y, &mut out) };
        if err != AX_SUCCESS || out.is_null() {
            if !out.is_null() {
                drop(CfRef(out));
            }
            return None;
        }
        let el = AxElement(CfRef(out));
        el.set_timeout();
        Some(el)
    }

    /// Process id owning the element.
    pub(crate) fn pid(&self) -> Option<libc::pid_t> {
        let mut pid: libc::pid_t = 0;
        // SAFETY: valid element and out-pointer.
        let err = unsafe { AXUIElementGetPid(self.0 .0, &mut pid) };
        (err == AX_SUCCESS).then_some(pid)
    }

    /// Reads an attribute (after re-applying the messaging timeout).
    pub(crate) fn attribute(&self, name: &str) -> Option<AxValue> {
        self.set_timeout();
        let attr = cf_string(name);
        let attr_ref = Retained::as_ptr(&attr) as CFTypeRef;
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: valid element, a CFString attribute name (toll-free bridged NSString) and an
        // out-pointer; on success `value` is a +1 reference.
        let err = unsafe { AXUIElementCopyAttributeValue(self.0 .0, attr_ref, &mut value) };
        if err != AX_SUCCESS || value.is_null() {
            if !value.is_null() {
                drop(CfRef(value));
            }
            return None;
        }
        let owned = CfRef(value);
        // SAFETY: `value` is a live CF object.
        let type_id = unsafe { CFGetTypeID(value) };
        // SAFETY: plain type-id getters.
        let (url_id, string_id, ax_id) = unsafe {
            (
                CFURLGetTypeID(),
                CFStringGetTypeID(),
                AXUIElementGetTypeID(),
            )
        };
        if type_id == url_id {
            // SAFETY: CFURL is toll-free bridged to NSURL; retaining adds our own reference.
            let url = unsafe { Retained::retain(value as *mut NSURL) }?;
            Some(AxValue::Url(url))
        } else if type_id == string_id {
            // SAFETY: CFString is toll-free bridged to NSString; retaining adds our own reference.
            let s = unsafe { Retained::retain(value as *mut NSString) }?;
            Some(AxValue::Text(s.to_string()))
        } else if type_id == ax_id {
            let el = AxElement(owned);
            el.set_timeout();
            Some(AxValue::Element(el))
        } else {
            Some(AxValue::Other)
        }
    }

    /// A string attribute.
    pub(crate) fn string_attribute(&self, name: &str) -> Option<String> {
        match self.attribute(name)? {
            AxValue::Text(s) => Some(s),
            _ => None,
        }
    }

    /// An element attribute (parent, window).
    pub(crate) fn element_attribute(&self, name: &str) -> Option<AxElement> {
        match self.attribute(name)? {
            AxValue::Element(e) => Some(e),
            _ => None,
        }
    }
}

// SAFETY: AXUIElementRef is a CF object usable from any thread; the wrapper only releases it.
unsafe impl Send for AxElement {}

pub(crate) const K_AX_ROLE: &str = "AXRole";
pub(crate) const K_AX_SUBROLE: &str = "AXSubrole";
pub(crate) const K_AX_URL: &str = "AXURL";
pub(crate) const K_AX_PARENT: &str = "AXParent";
pub(crate) const K_AX_WINDOW: &str = "AXWindow";
pub(crate) const K_AX_DOCUMENT: &str = "AXDocument";
pub(crate) const K_AX_DESCRIPTION: &str = "AXDescription";
pub(crate) const K_AX_WINDOW_ROLE: &str = "AXWindow";
pub(crate) const K_AX_APPLICATION_ROLE: &str = "AXApplication";
pub(crate) const K_AX_SCROLL_AREA_ROLE: &str = "AXScrollArea";
