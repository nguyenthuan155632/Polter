//! The ghost mark shown in the header band.

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{define_class, msg_send, AllocAnyThread, MainThreadOnly};
use objc2_app_kit::{NSBezierPath, NSGradient, NSResponder, NSView};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRect, NSSize};

use crate::components::Anchoring;
use crate::palette;

/// Side of the square the outline below is drawn in.
const UNIT: f64 = 112.0;

/// Outline of the ghost in a 112 x 112 box, y up: the left side, the zigzag hem from left to
/// right, then the right side; the dome closes the path.
const LEFT_SHOULDER: (f64, f64) = (8.0, 62.0);
const HEM: [(f64, f64); 9] = [
    (8.0, 0.0),
    (21.0, 10.0),
    (33.0, 0.0),
    (45.0, 10.0),
    (56.0, 0.0),
    (67.0, 10.0),
    (79.0, 0.0),
    (91.0, 10.0),
    (104.0, 0.0),
];
const RIGHT_SHOULDER: (f64, f64) = (104.0, 62.0);
const CROWN: (f64, f64) = (56.0, 112.0);
const EYES: [(f64, f64); 2] = [(40.0, 60.0), (72.0, 60.0)];
const EYE_RADIUS: f64 = 8.0;

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    /// Draws the ghost with a lilac gradient.
    pub(crate) struct GhostMarkView;

    impl GhostMarkView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let s = b.size.width.min(b.size.height) / UNIT;
            let ox = b.origin.x + (b.size.width - UNIT * s) / 2.0;
            let oy = b.origin.y + (b.size.height - UNIT * s) / 2.0;
            let at = |p: (f64, f64)| NSPoint::new(ox + p.0 * s, oy + p.1 * s);

            let body = NSBezierPath::bezierPath();
            body.moveToPoint(at(LEFT_SHOULDER));
            for p in HEM {
                body.lineToPoint(at(p));
            }
            body.lineToPoint(at(RIGHT_SHOULDER));
            body.curveToPoint_controlPoint1_controlPoint2(
                at(CROWN),
                at((RIGHT_SHOULDER.0, 90.5)),
                at((75.3, CROWN.1)),
            );
            body.curveToPoint_controlPoint1_controlPoint2(
                at(LEFT_SHOULDER),
                at((36.7, CROWN.1)),
                at((LEFT_SHOULDER.0, 90.5)),
            );
            body.closePath();
            let gradient = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(),
                &palette::ghost_bottom(),
                &palette::ghost_top(),
            );
            match gradient {
                Some(gradient) => gradient.drawInBezierPath_angle(&body, 90.0),
                None => {
                    palette::accent().setFill();
                    body.fill();
                }
            }

            palette::ghost_eyes().setFill();
            for eye in EYES {
                let r = EYE_RADIUS * s;
                let c = at(eye);
                NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(c.x - r, c.y - r),
                    NSSize::new(r * 2.0, r * 2.0),
                ))
                .fill();
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.setNeedsDisplay(true);
        }
    }

    // SAFETY: the subclass keeps NSObject's protocol semantics.
    unsafe impl NSObjectProtocol for GhostMarkView {}
);

impl GhostMarkView {
    /// Creates a square mark of `size` points.
    pub(crate) fn new(mtm: MainThreadMarker, size: f64) -> Retained<GhostMarkView> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: designated initializer of NSView.
        let view: Retained<GhostMarkView> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.fix_size(Some(size), Some(size));
        view
    }
}
