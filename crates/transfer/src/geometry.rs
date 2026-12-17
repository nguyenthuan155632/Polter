//! Points and rectangles of the drag and probe APIs: the CoreGraphics types on macOS and
//! plain types with the same fields elsewhere.

#[cfg(target_os = "macos")]
pub use objc2_core_foundation::{CGPoint, CGRect, CGSize};

#[cfg(not(target_os = "macos"))]
mod plain {
    /// A point.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct CGPoint {
        /// Horizontal coordinate.
        pub x: f64,
        /// Vertical coordinate.
        pub y: f64,
    }

    impl CGPoint {
        /// The origin.
        pub const ZERO: CGPoint = CGPoint { x: 0.0, y: 0.0 };

        /// A point at `(x, y)`.
        pub const fn new(x: f64, y: f64) -> Self {
            Self { x, y }
        }
    }

    /// A size.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct CGSize {
        /// Width.
        pub width: f64,
        /// Height.
        pub height: f64,
    }

    impl CGSize {
        /// No size.
        pub const ZERO: CGSize = CGSize {
            width: 0.0,
            height: 0.0,
        };

        /// A size of `width` by `height`.
        pub const fn new(width: f64, height: f64) -> Self {
            Self { width, height }
        }
    }

    /// A rectangle.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct CGRect {
        /// Corner with the smallest coordinates (for a positive size).
        pub origin: CGPoint,
        /// Width and height; may be negative.
        pub size: CGSize,
    }

    impl CGRect {
        /// The empty rectangle at the origin.
        pub const ZERO: CGRect = CGRect {
            origin: CGPoint::ZERO,
            size: CGSize::ZERO,
        };

        /// A rectangle from its origin and size.
        pub const fn new(origin: CGPoint, size: CGSize) -> Self {
            Self { origin, size }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use plain::{CGPoint, CGRect, CGSize};
