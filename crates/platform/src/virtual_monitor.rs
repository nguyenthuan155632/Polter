//! Virtual display built on the private CoreGraphics `CGVirtualDisplay` classes, reached through
//! the Objective-C runtime.

use std::ffi::{c_void, CStr};
use std::fmt;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSString};

use crate::cg::CGDirectDisplayID;

extern "C" {
    /// The main dispatch queue (`dispatch_get_main_queue()` is a macro for its address).
    static _dispatch_main_q: c_void;
}

/// Why the virtual display could not be created or configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualMonitorError {
    /// A private CoreGraphics class is not available on this system.
    MissingClass(&'static str),
    /// A private class lacks a selector this code sends.
    MissingSelector(&'static str, &'static str),
    /// WindowServer refused to create the display.
    CreationFailed,
}

impl fmt::Display for VirtualMonitorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingClass(class) => write!(f, "class {class} is unavailable"),
            Self::MissingSelector(class, selector) => {
                write!(f, "{class} does not respond to {selector}")
            }
            Self::CreationFailed => f.write_str("the virtual display could not be created"),
        }
    }
}

impl std::error::Error for VirtualMonitorError {}

/// A virtual monitor; dropping it disconnects the monitor from WindowServer.
pub struct VirtualMonitor {
    display: Retained<AnyObject>,
}

impl fmt::Debug for VirtualMonitor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualMonitor")
            .field("display_id", &self.display_id())
            .finish()
    }
}

fn class(name: &'static CStr) -> Result<&'static AnyClass, VirtualMonitorError> {
    AnyClass::get(name).ok_or(VirtualMonitorError::MissingClass(static_str(name)))
}

fn static_str(name: &'static CStr) -> &'static str {
    name.to_str().unwrap_or("?")
}

fn require(
    cls: &AnyClass,
    class_name: &'static CStr,
    selectors: &[(Sel, &'static str)],
) -> Result<(), VirtualMonitorError> {
    for (sel, name) in selectors {
        if !cls.responds_to(*sel) {
            return Err(VirtualMonitorError::MissingSelector(
                static_str(class_name),
                name,
            ));
        }
    }
    Ok(())
}

/// Longest side of a virtual monitor, in pixels.
pub const LARGEST_PIXELS: u32 = 8192;

const DESCRIPTOR: &CStr = c"CGVirtualDisplayDescriptor";
const DISPLAY: &CStr = c"CGVirtualDisplay";
const SETTINGS: &CStr = c"CGVirtualDisplaySettings";
const MODE: &CStr = c"CGVirtualDisplayMode";

impl VirtualMonitor {
    /// Creates a virtual monitor with the given name (vendor 0x5456, product 1, serial 1,
    /// up to 8192 x 8192 pixels, 520 x 325 mm), its callbacks on the main queue.
    pub fn new(name: &str) -> Result<Self, VirtualMonitorError> {
        Self::numbered(name, 1)
    }

    /// [`Self::new`] with another serial number, so that a second monitor is told apart from
    /// the first (macOS keeps its arrangement under the serial).
    pub fn numbered(name: &str, serial: u32) -> Result<Self, VirtualMonitorError> {
        let descriptor_class = class(DESCRIPTOR)?;
        let display_class = class(DISPLAY)?;
        require(
            descriptor_class,
            DESCRIPTOR,
            &[
                (sel!(setDispatchQueue:), "setDispatchQueue:"),
                (sel!(setName:), "setName:"),
                (sel!(setVendorID:), "setVendorID:"),
                (sel!(setProductID:), "setProductID:"),
                (sel!(setSerialNum:), "setSerialNum:"),
                (sel!(setMaxPixelsWide:), "setMaxPixelsWide:"),
                (sel!(setMaxPixelsHigh:), "setMaxPixelsHigh:"),
                (sel!(setSizeInMillimeters:), "setSizeInMillimeters:"),
            ],
        )?;
        require(
            display_class,
            DISPLAY,
            &[
                (sel!(initWithDescriptor:), "initWithDescriptor:"),
                (sel!(applySettings:), "applySettings:"),
                (sel!(displayID), "displayID"),
            ],
        )?;

        // SAFETY: `new` on an NSObject subclass returns a +1 instance or nil.
        let descriptor: Option<Retained<AnyObject>> = unsafe { msg_send![descriptor_class, new] };
        let descriptor = descriptor.ok_or(VirtualMonitorError::CreationFailed)?;
        let name = NSString::from_str(name);
        let main_queue: *mut AnyObject = (&raw const _dispatch_main_q).cast_mut().cast();
        // SAFETY: the selectors were checked above; argument types follow the private
        // interface (dispatch queue object, NSString, uint32_t and CGSize properties).
        unsafe {
            let _: () = msg_send![&*descriptor, setDispatchQueue: main_queue];
            let _: () = msg_send![&*descriptor, setName: &*name];
            let _: () = msg_send![&*descriptor, setVendorID: 0x5456u32];
            let _: () = msg_send![&*descriptor, setProductID: 1u32];
            let _: () = msg_send![&*descriptor, setSerialNum: serial];
            let _: () = msg_send![&*descriptor, setMaxPixelsWide: LARGEST_PIXELS];
            let _: () = msg_send![&*descriptor, setMaxPixelsHigh: LARGEST_PIXELS];
            let _: () = msg_send![&*descriptor, setSizeInMillimeters: CGSize::new(520.0, 325.0)];
        }
        // SAFETY: `alloc` on an NSObject subclass.
        let allocated: Allocated<AnyObject> = unsafe { msg_send![display_class, alloc] };
        // SAFETY: `initWithDescriptor:` was checked above and takes the descriptor object.
        let display: Option<Retained<AnyObject>> =
            unsafe { msg_send![allocated, initWithDescriptor: &*descriptor] };
        let display = display.ok_or(VirtualMonitorError::CreationFailed)?;
        Ok(Self { display })
    }

    /// CoreGraphics id of the virtual display.
    pub fn display_id(&self) -> CGDirectDisplayID {
        // SAFETY: `displayID` was checked in `new` and returns a CGDirectDisplayID.
        unsafe { msg_send![&*self.display, displayID] }
    }

    /// Publishes a single width x height mode at 60 Hz, HiDPI when asked; returns what
    /// `applySettings:` returned.
    pub fn configure(
        &self,
        width: usize,
        height: usize,
        retina: bool,
    ) -> Result<bool, VirtualMonitorError> {
        let settings_class = class(SETTINGS)?;
        let mode_class = class(MODE)?;
        require(
            settings_class,
            SETTINGS,
            &[
                (sel!(setHiDPI:), "setHiDPI:"),
                (sel!(setModes:), "setModes:"),
            ],
        )?;
        require(
            mode_class,
            MODE,
            &[(
                sel!(initWithWidth:height:refreshRate:),
                "initWithWidth:height:refreshRate:",
            )],
        )?;
        // SAFETY: `new` on an NSObject subclass returns a +1 instance or nil.
        let settings: Option<Retained<AnyObject>> = unsafe { msg_send![settings_class, new] };
        let settings = settings.ok_or(VirtualMonitorError::CreationFailed)?;
        // SAFETY: `alloc` on an NSObject subclass.
        let allocated: Allocated<AnyObject> = unsafe { msg_send![mode_class, alloc] };
        // The runtime declares the sizes as unsigned int; the 64-bit NSUInteger of the
        // header is truncated by the callee the same way.
        let (width, height) = (width as u32, height as u32);
        // SAFETY: the initializer was checked above; unsigned int, unsigned int, CGFloat.
        let mode: Option<Retained<AnyObject>> = unsafe {
            msg_send![allocated, initWithWidth: width, height: height, refreshRate: 60.0f64]
        };
        let mode = mode.ok_or(VirtualMonitorError::CreationFailed)?;
        let modes = NSArray::from_retained_slice(&[mode]);
        // SAFETY: the selectors were checked above; `hiDPI` is an unsigned int property,
        // `modes` an NSArray, `applySettings:` returns BOOL.
        let applied: bool = unsafe {
            let _: () = msg_send![&*settings, setHiDPI: u32::from(retina)];
            let _: () = msg_send![&*settings, setModes: &*modes];
            msg_send![&*self.display, applySettings: &*settings]
        };
        Ok(applied)
    }
}
