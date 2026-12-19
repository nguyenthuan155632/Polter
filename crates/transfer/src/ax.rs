//! Accessibility (AXUIElement) and CoreFoundation calls the framework crates do not cover,
//! shared by the drop probe, the viewer launcher and the window sharing of the app.

use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSString, NSURL};
use std::ffi::c_void;
use std::sync::OnceLock;

type CFTypeRef = *const c_void;
type CFTypeID = usize;
type AXError = i32;

const AX_SUCCESS: AXError = 0;
/// `kAXValueCGPointType`.
const AX_VALUE_POINT: u32 = 1;
/// `kAXValueCGSizeType`.
const AX_VALUE_SIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: libc::pid_t) -> CFTypeRef;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, limit_secs: f32) -> AXError;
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
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: CFTypeRef, action: CFTypeRef) -> AXError;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
    fn AXValueGetTypeID() -> CFTypeID;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFURLGetTypeID() -> CFTypeID;
    fn CFArrayGetTypeID() -> CFTypeID;
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFNumberCreate(allocator: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
    fn CFArrayCreate(
        allocator: CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        callbacks: *const c_void,
    ) -> CFTypeRef;
    static kCFTypeArrayCallBacks: c_void;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
}

/// Seconds each AX call of the drop probe may wait for the target app.
pub const AX_REPLY_LIMIT_SECS: f32 = 0.15;

/// Whether this process is trusted for Accessibility.
pub fn is_process_trusted() -> bool {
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

/// Value of an AX attribute, reduced to the types the callers look at.
pub enum AxValue {
    /// A URL.
    Url(Retained<NSURL>),
    /// A string.
    Text(String),
    /// Another element.
    Element(AxElement),
    /// A list of elements (other list members are skipped).
    Elements(Vec<AxElement>),
    /// A Boolean.
    Flag(bool),
    /// A point (`AXPosition`).
    Point(CGPoint),
    /// A size (`AXSize`).
    Size(CGSize),
    /// Anything else.
    Other,
}

/// An owned AXUIElement and how long calls on it may wait for the app.
pub struct AxElement {
    cf: CfRef,
    limit: f32,
}

fn to_cfstring(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// `kCFNumberSInt32Type`.
const CF_NUMBER_SINT32: isize = 3;
/// `kCFNumberSInt64Type`.
const CF_NUMBER_SINT64: isize = 4;
/// Every Space: current, other and user Spaces.
const ALL_SPACES: i32 = 7;

type MainConnectionFn = unsafe extern "C" fn() -> i32;
type SpacesForWindowsFn = unsafe extern "C" fn(i32, i32, CFTypeRef) -> CFTypeRef;

/// A WindowServer function by name; not in the public headers, so looked up at run time.
fn window_server_function(name: &'static std::ffi::CStr, slot: &OnceLock<usize>) -> usize {
    *slot.get_or_init(|| {
        // SAFETY: looking up a symbol by a NUL-terminated name in the loaded images.
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) as usize }
    })
}

/// The Spaces window `window` is placed on (empty when it is ordered out, as an unselected
/// native tab is); `None` when the window server cannot be asked.
pub fn window_spaces(window: u32) -> Option<Vec<u64>> {
    static CONNECTION: OnceLock<usize> = OnceLock::new();
    static SPACES: OnceLock<usize> = OnceLock::new();
    let connection = window_server_function(c"CGSMainConnectionID", &CONNECTION);
    let spaces = window_server_function(c"CGSCopySpacesForWindows", &SPACES);
    if connection == 0 || spaces == 0 {
        return None;
    }
    // SAFETY: found symbols are these functions with these signatures.
    let (connection, spaces) = unsafe {
        (
            std::mem::transmute::<usize, MainConnectionFn>(connection),
            std::mem::transmute::<usize, SpacesForWindowsFn>(spaces),
        )
    };
    let number = window as i32;
    // SAFETY: a CFNumber from a valid SInt32; owned below.
    let number = CfRef(unsafe {
        CFNumberCreate(
            std::ptr::null(),
            CF_NUMBER_SINT32,
            (&number as *const i32).cast(),
        )
    });
    if number.0.is_null() {
        return None;
    }
    // SAFETY: a one-element array of a live CFNumber, with the standard callbacks.
    let windows = CfRef(unsafe {
        CFArrayCreate(
            std::ptr::null(),
            &number.0,
            1,
            std::ptr::addr_of!(kCFTypeArrayCallBacks),
        )
    });
    if windows.0.is_null() {
        return None;
    }
    // SAFETY: the connection of this process and a live array of window numbers; the result
    // is a +1 array (or null), owned below.
    let found = CfRef(unsafe { spaces(connection(), ALL_SPACES, windows.0) });
    if found.0.is_null() {
        return None;
    }
    // SAFETY: `found` is live; checked to be an array before reading it.
    if unsafe { CFGetTypeID(found.0) != CFArrayGetTypeID() } {
        return None;
    }
    let count = unsafe { CFArrayGetCount(found.0) };
    let mut ids = Vec::new();
    for index in 0..count {
        // SAFETY: `index` is within the array; items are borrowed.
        let item = unsafe { CFArrayGetValueAtIndex(found.0, index) };
        if item.is_null() || unsafe { CFGetTypeID(item) != CFNumberGetTypeID() } {
            continue;
        }
        let mut id = 0u64;
        // SAFETY: `item` is a CFNumber; `id` has room for an SInt64.
        let read =
            unsafe { CFNumberGetValue(item, CF_NUMBER_SINT64, (&mut id as *mut u64).cast()) };
        if read != 0 {
            ids.push(id);
        }
    }
    Some(ids)
}

/// `_AXUIElementGetWindow`, which gives the window number of a window element. It is not in
/// the public headers, so it is looked up at run time and its absence is tolerated.
type GetWindowFn = unsafe extern "C" fn(CFTypeRef, *mut u32) -> AXError;

fn get_window_fn() -> Option<GetWindowFn> {
    static FUNCTION: OnceLock<usize> = OnceLock::new();
    let address = *FUNCTION.get_or_init(|| {
        // SAFETY: looking up a symbol by a NUL-terminated name in the loaded images.
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"_AXUIElementGetWindow".as_ptr()) as usize }
    });
    // SAFETY: a found symbol is the function with this signature.
    (address != 0).then(|| unsafe { std::mem::transmute::<usize, GetWindowFn>(address) })
}

impl AxElement {
    fn adopt(raw: CFTypeRef, limit: f32) -> Option<AxElement> {
        if raw.is_null() {
            return None;
        }
        let element = AxElement {
            cf: CfRef(raw),
            limit,
        };
        element.set_timeout();
        Some(element)
    }

    /// The system-wide element, with the probe's messaging timeout.
    pub fn desktop_element() -> Option<AxElement> {
        // SAFETY: returns a +1 AXUIElementRef or NULL.
        AxElement::adopt(
            unsafe { AXUIElementCreateSystemWide() },
            AX_REPLY_LIMIT_SECS,
        )
    }

    /// The element of the app with process id `pid`; calls on it and on the elements read
    /// from it may wait `limit_secs` for the app.
    pub fn application(pid: libc::pid_t, limit_secs: f32) -> Option<AxElement> {
        // SAFETY: returns a +1 AXUIElementRef or NULL for any pid.
        AxElement::adopt(unsafe { AXUIElementCreateApplication(pid) }, limit_secs)
    }

    /// Another owned reference to the same element.
    pub fn retained(&self) -> AxElement {
        AxElement {
            // SAFETY: `self.cf.0` is a live CF object; CFRetain returns it with +1.
            cf: CfRef(unsafe { CFRetain(self.cf.0) }),
            limit: self.limit,
        }
    }

    fn set_timeout(&self) {
        // SAFETY: `self.cf.0` is a live AXUIElementRef.
        unsafe { AXUIElementSetMessagingTimeout(self.cf.0, self.limit) };
    }

    /// Hit-tests screen point `(x, y)` (top-left origin).
    pub fn element_at(&self, x: f32, y: f32) -> Option<AxElement> {
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: valid element and out-pointer; on success `out` is a +1 reference.
        let err = unsafe { AXUIElementCopyElementAtPosition(self.cf.0, x, y, &mut out) };
        if err != AX_SUCCESS {
            drop(CfRef(out));
            return None;
        }
        AxElement::adopt(out, self.limit)
    }

    /// Process id owning the element.
    pub fn pid(&self) -> Option<libc::pid_t> {
        let mut pid: libc::pid_t = 0;
        // SAFETY: valid element and out-pointer.
        let err = unsafe { AXUIElementGetPid(self.cf.0, &mut pid) };
        (err == AX_SUCCESS).then_some(pid)
    }

    /// Window number of a window element, when the system tells.
    pub fn window_number(&self) -> Option<u32> {
        let get_window = get_window_fn()?;
        let mut number: u32 = 0;
        // SAFETY: valid element and out-pointer, matching the function's signature.
        let err = unsafe { get_window(self.cf.0, &mut number) };
        (err == AX_SUCCESS && number != 0).then_some(number)
    }

    /// Reads an attribute (after re-applying the messaging timeout).
    pub fn attribute(&self, name: &str) -> Option<AxValue> {
        self.set_timeout();
        let attr = to_cfstring(name);
        let attr_ref = Retained::as_ptr(&attr) as CFTypeRef;
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: valid element, a CFString attribute name (toll-free bridged NSString) and an
        // out-pointer; on success `value` is a +1 reference.
        let err = unsafe { AXUIElementCopyAttributeValue(self.cf.0, attr_ref, &mut value) };
        if err != AX_SUCCESS || value.is_null() {
            drop(CfRef(value));
            return None;
        }
        let owned = CfRef(value);
        // SAFETY: `value` is a live CF object.
        let type_id = unsafe { CFGetTypeID(value) };
        // SAFETY: plain type-id getters.
        let (url_id, string_id, ax_id, array_id, bool_id, value_id) = unsafe {
            (
                CFURLGetTypeID(),
                CFStringGetTypeID(),
                AXUIElementGetTypeID(),
                CFArrayGetTypeID(),
                CFBooleanGetTypeID(),
                AXValueGetTypeID(),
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
            let el = AxElement {
                cf: owned,
                limit: self.limit,
            };
            el.set_timeout();
            Some(AxValue::Element(el))
        } else if type_id == array_id {
            // SAFETY: `value` is a live CFArray.
            let count = unsafe { CFArrayGetCount(value) };
            let mut elements = Vec::new();
            for index in 0..count {
                // SAFETY: the index is in bounds; the item is owned by the array.
                let item = unsafe { CFArrayGetValueAtIndex(value, index) };
                // SAFETY: `item` is a live CF object.
                if item.is_null() || unsafe { CFGetTypeID(item) } != ax_id {
                    continue;
                }
                // SAFETY: retaining an item of the array gives us our own reference.
                let retained = unsafe { CFRetain(item) };
                if let Some(element) = AxElement::adopt(retained, self.limit) {
                    elements.push(element);
                }
            }
            Some(AxValue::Elements(elements))
        } else if type_id == bool_id {
            // SAFETY: `value` is a live CFBoolean.
            Some(AxValue::Flag(unsafe { CFBooleanGetValue(value) } != 0))
        } else if type_id == value_id {
            let mut point = CGPoint::new(0.0, 0.0);
            let mut size = CGSize::new(0.0, 0.0);
            // SAFETY: `value` is a live AXValue; each out-pointer matches the asked type.
            unsafe {
                if AXValueGetValue(value, AX_VALUE_POINT, (&raw mut point).cast()) != 0 {
                    Some(AxValue::Point(point))
                } else if AXValueGetValue(value, AX_VALUE_SIZE, (&raw mut size).cast()) != 0 {
                    Some(AxValue::Size(size))
                } else {
                    Some(AxValue::Other)
                }
            }
        } else {
            Some(AxValue::Other)
        }
    }

    /// A string attribute.
    pub fn string_attribute(&self, name: &str) -> Option<String> {
        match self.attribute(name)? {
            AxValue::Text(s) => Some(s),
            _ => None,
        }
    }

    /// An element attribute (parent, window).
    pub fn element_attribute(&self, name: &str) -> Option<AxElement> {
        match self.attribute(name)? {
            AxValue::Element(e) => Some(e),
            _ => None,
        }
    }

    /// A list-of-elements attribute (windows, children); empty when absent.
    pub fn elements_attribute(&self, name: &str) -> Vec<AxElement> {
        match self.attribute(name) {
            Some(AxValue::Elements(elements)) => elements,
            _ => Vec::new(),
        }
    }

    /// A Boolean attribute.
    pub fn bool_attribute(&self, name: &str) -> Option<bool> {
        match self.attribute(name)? {
            AxValue::Flag(flag) => Some(flag),
            _ => None,
        }
    }

    /// A number attribute (`AXValue` of a radio button), with a Boolean read as 0 or 1.
    pub fn number_attribute(&self, name: &str) -> Option<i64> {
        self.set_timeout();
        let attr = to_cfstring(name);
        let attr_ref = Retained::as_ptr(&attr) as CFTypeRef;
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: valid element, a CFString attribute name and an out-pointer; on success
        // `value` is a +1 reference, owned below.
        let err = unsafe { AXUIElementCopyAttributeValue(self.cf.0, attr_ref, &mut value) };
        let owned = CfRef(value);
        if err != AX_SUCCESS || owned.0.is_null() {
            return None;
        }
        // SAFETY: `owned` is a live CF object; plain type-id getters.
        let type_id = unsafe { CFGetTypeID(owned.0) };
        if type_id == unsafe { CFBooleanGetTypeID() } {
            // SAFETY: `owned` is a live CFBoolean.
            return Some(i64::from(unsafe { CFBooleanGetValue(owned.0) } != 0));
        }
        if type_id != unsafe { CFNumberGetTypeID() } {
            return None;
        }
        let mut number = 0i64;
        // SAFETY: `owned` is a CFNumber; `number` has room for an SInt64.
        let read = unsafe {
            CFNumberGetValue(owned.0, CF_NUMBER_SINT64, (&mut number as *mut i64).cast())
        };
        (read != 0).then_some(number)
    }

    /// `AXPosition` and `AXSize` of a window, in global points (top-left origin).
    pub fn frame(&self) -> Option<(CGPoint, CGSize)> {
        let Some(AxValue::Point(origin)) = self.attribute(K_AX_POSITION) else {
            return None;
        };
        let Some(AxValue::Size(size)) = self.attribute(K_AX_SIZE) else {
            return None;
        };
        Some((origin, size))
    }

    fn set_value(&self, name: &str, value: CFTypeRef) -> bool {
        self.set_timeout();
        let attr = to_cfstring(name);
        let attr_ref = Retained::as_ptr(&attr) as CFTypeRef;
        // SAFETY: valid element, a CFString attribute name and a live CF value.
        unsafe { AXUIElementSetAttributeValue(self.cf.0, attr_ref, value) == AX_SUCCESS }
    }

    /// Sets a Boolean attribute.
    pub fn set_bool(&self, name: &str, flag: bool) -> bool {
        // SAFETY: reading immutable CoreFoundation constants.
        let value = unsafe {
            if flag {
                kCFBooleanTrue
            } else {
                kCFBooleanFalse
            }
        };
        self.set_value(name, value)
    }

    /// Sets `AXPosition`.
    pub fn set_position(&self, origin: CGPoint) -> bool {
        // SAFETY: the pointer matches the CGPoint value type; the result is +1 or NULL.
        let value = CfRef(unsafe { AXValueCreate(AX_VALUE_POINT, (&raw const origin).cast()) });
        !value.0.is_null() && self.set_value(K_AX_POSITION, value.0)
    }

    /// Sets `AXSize`.
    pub fn set_size(&self, size: CGSize) -> bool {
        // SAFETY: the pointer matches the CGSize value type; the result is +1 or NULL.
        let value = CfRef(unsafe { AXValueCreate(AX_VALUE_SIZE, (&raw const size).cast()) });
        !value.0.is_null() && self.set_value(K_AX_SIZE, value.0)
    }

    /// Performs an action (`AXRaise`, `AXPress`).
    pub fn perform(&self, action: &str) -> bool {
        self.set_timeout();
        let name = to_cfstring(action);
        // SAFETY: valid element and a CFString action name (toll-free bridged NSString).
        unsafe {
            AXUIElementPerformAction(self.cf.0, Retained::as_ptr(&name) as CFTypeRef) == AX_SUCCESS
        }
    }
}

// SAFETY: AXUIElementRef is a CF object usable from any thread; the wrapper only releases it.
unsafe impl Send for AxElement {}

/// `AXRole`.
pub const K_AX_ROLE: &str = "AXRole";
/// `AXSubrole`.
pub const K_AX_SUBROLE: &str = "AXSubrole";
/// `AXURL`.
pub const K_AX_URL: &str = "AXURL";
/// `AXParent`.
pub const K_AX_PARENT: &str = "AXParent";
/// `AXWindow`.
pub const K_AX_WINDOW: &str = "AXWindow";
/// `AXDocument`.
pub const K_AX_DOCUMENT: &str = "AXDocument";
/// `AXDescription`.
pub const K_AX_DESCRIPTION: &str = "AXDescription";
/// Role of windows.
pub const K_AX_WINDOW_ROLE: &str = "AXWindow";
/// Role of applications.
pub const K_AX_APPLICATION_ROLE: &str = "AXApplication";
/// Role of scroll areas.
pub const K_AX_SCROLL_AREA_ROLE: &str = "AXScrollArea";
/// `AXTitle`.
pub const K_AX_TITLE: &str = "AXTitle";
/// `AXWindows` of an application.
pub const K_AX_WINDOWS: &str = "AXWindows";
/// `AXChildren`.
pub const K_AX_CHILDREN: &str = "AXChildren";
/// `AXMenuBar` of an application.
pub const K_AX_MENU_BAR: &str = "AXMenuBar";
/// `AXMinimized` of a window.
pub const K_AX_MINIMIZED: &str = "AXMinimized";
/// `AXFullScreen` of a window.
pub const K_AX_FULL_SCREEN: &str = "AXFullScreen";
/// `AXPosition` of a window.
pub const K_AX_POSITION: &str = "AXPosition";
/// `AXSize` of a window.
pub const K_AX_SIZE: &str = "AXSize";
/// The action that brings a window to the front of its app.
pub const K_AX_RAISE: &str = "AXRaise";
/// Whether the app is the one in front; settable.
pub const K_AX_FRONTMOST: &str = "AXFrontmost";
/// Whether the window is its app's main window; settable.
pub const K_AX_MAIN: &str = "AXMain";
/// The action that presses a button or menu item.
pub const K_AX_PRESS: &str = "AXPress";
/// `AXValue` (of a radio button: 1 when selected).
pub const K_AX_VALUE: &str = "AXValue";
/// `AXTabs` of a tab group: its tab buttons.
pub const K_AX_TABS: &str = "AXTabs";
/// Role of tab groups.
pub const K_AX_TAB_GROUP_ROLE: &str = "AXTabGroup";
/// Role of radio buttons (the tabs of a tab group).
pub const K_AX_RADIO_BUTTON_ROLE: &str = "AXRadioButton";
