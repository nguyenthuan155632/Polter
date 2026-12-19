//! The mark shown in the header band: a ghost peeking out from behind an eclipse, the same
//! picture as the app icon (`web/assets/polter-icon.svg`).

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_app_kit::{NSBezierPath, NSResponder, NSView};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRect, NSSize};

use crate::components::Anchoring;
use crate::palette::rgb;

/// Side of the square the icon is drawn in, y down as in the icon's SVG.
const UNIT: f64 = 1024.0;
/// Corner radius of the icon's dark tile.
const TILE_RADIUS: f64 = 300.0;
/// Centre and radius of the eclipse, and the width of its bright rim.
const ECLIPSE: (f64, f64) = (450.0, 470.0);
const ECLIPSE_RADIUS: f64 = 220.0;
const RIM_WIDTH: f64 = 16.0;
/// Rings of the corona outside the rim: distance from the eclipse's centre and opacity. They
/// stand in for the blur of the icon.
const CORONA: [(f64, f64); 4] = [(236.0, 0.34), (250.0, 0.22), (264.0, 0.12), (278.0, 0.05)];
const CORONA_RING_WIDTH: f64 = 14.0;
/// The ghost leans by this angle about this point.
const LEAN_DEGREES: f64 = 12.0;
const LEAN_ABOUT: (f64, f64) = (630.0, 600.0);
/// The ghost before it leans: where the dome starts and ends, its top, and the hem as
/// (control point, end point) of each wave from right to left.
const DOME_LEFT: (f64, f64) = (525.0, 540.0);
const DOME_TOP: (f64, f64) = (630.0, 435.0);
const DOME_RIGHT: (f64, f64) = (735.0, 540.0);
const HEM_START: (f64, f64) = (735.0, 690.0);
const HEM: [((f64, f64), (f64, f64)); 3] = [
    ((700.0, 664.0), (665.0, 690.0)),
    ((630.0, 716.0), (595.0, 690.0)),
    ((560.0, 664.0), (525.0, 690.0)),
];
/// The ghost's eye: centre, radii of the iris and radius of the pupil.
const EYE: (f64, f64) = (692.0, 552.0);
const IRIS: (f64, f64) = (26.0, 17.0);
const PUPIL: f64 = 8.0;
/// Outline of the pointer on the eclipse.
const POINTER: [(f64, f64); 7] = [
    (420.0, 410.0),
    (420.0, 510.0),
    (444.0, 486.0),
    (463.0, 527.0),
    (481.0, 518.0),
    (462.0, 478.0),
    (496.0, 476.0),
];
/// Distance of a quarter circle's control points from its ends, as a share of the radius.
const QUARTER: f64 = 0.552_284_75;

/// Colours of the icon; they do not follow the appearance.
const UMBRA: u32 = 0x08080d;
const RIM: u32 = 0xf9d9a6;
const EMBER: u32 = 0xf4b860;
const BONE: u32 = 0xf7f3ec;

/// A point of the leaning ghost in the icon's square.
fn lean((x, y): (f64, f64)) -> (f64, f64) {
    let (sin, cos) = LEAN_DEGREES.to_radians().sin_cos();
    let (dx, dy) = (x - LEAN_ABOUT.0, y - LEAN_ABOUT.1);
    (
        LEAN_ABOUT.0 + dx * cos - dy * sin,
        LEAN_ABOUT.1 + dx * sin + dy * cos,
    )
}

/// The control points of a cubic curve that draws the quadratic one from `from` to `to`
/// with control point `control`.
fn cubic_controls(
    from: (f64, f64),
    control: (f64, f64),
    to: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let toward = |end: (f64, f64)| {
        (
            end.0 + (control.0 - end.0) * 2.0 / 3.0,
            end.1 + (control.1 - end.1) * 2.0 / 3.0,
        )
    };
    (toward(from), toward(to))
}

/// A point in the icon's square.
type Spot = (f64, f64);

/// The rightmost point of an ellipse and, starting there, its four quarter curves as
/// (control 1, control 2, end).
fn ellipse_quarters((cx, cy): Spot, (rx, ry): (f64, f64)) -> (Spot, [(Spot, Spot, Spot); 4]) {
    let (kx, ky) = (rx * QUARTER, ry * QUARTER);
    (
        (cx + rx, cy),
        [
            ((cx + rx, cy + ky), (cx + kx, cy + ry), (cx, cy + ry)),
            ((cx - kx, cy + ry), (cx - rx, cy + ky), (cx - rx, cy)),
            ((cx - rx, cy - ky), (cx - kx, cy - ry), (cx, cy - ry)),
            ((cx + kx, cy - ry), (cx + rx, cy - ky), (cx + rx, cy)),
        ],
    )
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    /// Draws the app icon: a ghost peeking out from behind an eclipse.
    pub(crate) struct GhostMarkView;

    impl GhostMarkView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let s = b.size.width.min(b.size.height) / UNIT;
            let ox = b.origin.x + (b.size.width - UNIT * s) / 2.0;
            let oy = b.origin.y + (b.size.height - UNIT * s) / 2.0;
            // The icon's y runs down, the view's up.
            let at = |p: (f64, f64)| NSPoint::new(ox + p.0 * s, oy + (UNIT - p.1) * s);
            let circle = |centre: (f64, f64), radius: f64| {
                let c = at(centre);
                let r = radius * s;
                NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(c.x - r, c.y - r),
                    NSSize::new(r * 2.0, r * 2.0),
                ))
            };

            rgb(UMBRA).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(NSPoint::new(ox, oy), NSSize::new(UNIT * s, UNIT * s)),
                TILE_RADIUS * s,
                TILE_RADIUS * s,
            )
            .fill();

            // The ghost, behind the eclipse.
            let body = NSBezierPath::bezierPath();
            body.moveToPoint(at(lean(DOME_LEFT)));
            let reach = (DOME_TOP.0 - DOME_LEFT.0) * QUARTER;
            body.curveToPoint_controlPoint1_controlPoint2(
                at(lean(DOME_TOP)),
                at(lean((DOME_LEFT.0, DOME_LEFT.1 - reach))),
                at(lean((DOME_TOP.0 - reach, DOME_TOP.1))),
            );
            body.curveToPoint_controlPoint1_controlPoint2(
                at(lean(DOME_RIGHT)),
                at(lean((DOME_TOP.0 + reach, DOME_TOP.1))),
                at(lean((DOME_RIGHT.0, DOME_RIGHT.1 - reach))),
            );
            body.lineToPoint(at(lean(HEM_START)));
            let mut from = HEM_START;
            for (control, to) in HEM {
                let (c1, c2) = cubic_controls(from, control, to);
                body.curveToPoint_controlPoint1_controlPoint2(
                    at(lean(to)),
                    at(lean(c1)),
                    at(lean(c2)),
                );
                from = to;
            }
            body.closePath();
            rgb(BONE).setFill();
            body.fill();

            let (start, quarters) = ellipse_quarters(EYE, IRIS);
            let iris = NSBezierPath::bezierPath();
            iris.moveToPoint(at(lean(start)));
            for (c1, c2, to) in quarters {
                iris.curveToPoint_controlPoint1_controlPoint2(
                    at(lean(to)),
                    at(lean(c1)),
                    at(lean(c2)),
                );
            }
            iris.closePath();
            rgb(EMBER).setFill();
            iris.fill();
            rgb(UMBRA).setFill();
            circle(lean(EYE), PUPIL).fill();

            // The corona, over the ghost as in the icon.
            for (radius, opacity) in CORONA {
                let ring = circle(ECLIPSE, radius);
                ring.setLineWidth(CORONA_RING_WIDTH * s);
                rgb(EMBER).colorWithAlphaComponent(opacity).setStroke();
                ring.stroke();
            }

            let disc = circle(ECLIPSE, ECLIPSE_RADIUS);
            rgb(UMBRA).setFill();
            disc.fill();
            disc.setLineWidth(RIM_WIDTH * s);
            rgb(RIM).setStroke();
            disc.stroke();

            let pointer = NSBezierPath::bezierPath();
            pointer.moveToPoint(at(POINTER[0]));
            for p in &POINTER[1..] {
                pointer.lineToPoint(at(*p));
            }
            pointer.closePath();
            rgb(EMBER).setFill();
            pointer.fill();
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
