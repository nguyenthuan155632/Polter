// Draws the synthetic pointer used in trackpad mode on touch screens, and fades the stats
// badge and the mouse pad when the pointer passes over them.

/** Radius of the rounded top corners of the mouse pad, used to clip its hit area. */
const PAD_CORNER_RADIUS = 76;
/** Extra margin around the stats badge inside which it hides from the pointer. */
const BADGE_MARGIN = 12;

/**
 * `state.pos` is the pointer position in 0..1 remote coordinates and `state.buttons` the
 * held button mask. Returns the drawing functions used by the touch gesture handlers.
 */
export function createTouchPointer({ viewport, touchUi, pointerEl, touchMode, state }) {
  const mousePad = document.getElementById('mouse-pad');
  const statsBadge = document.getElementById('stats-badge');
  let padRect = null;
  let badgeRect = null;
  const forgetPadRect = () => {
    padRect = null;
  };
  const forgetBadgeRect = () => {
    badgeRect = null;
  };
  if (mousePad) {
    window.addEventListener('resize', forgetPadRect, { passive: true });
    window.visualViewport?.addEventListener('resize', forgetPadRect, { passive: true });
    new MutationObserver(forgetPadRect).observe(mousePad, { attributes: true, attributeFilter: ['hidden'] });
  }
  if (statsBadge) {
    window.addEventListener('resize', forgetBadgeRect, { passive: true });
    window.visualViewport?.addEventListener('resize', forgetBadgeRect, { passive: true });
    new MutationObserver(forgetBadgeRect).observe(statsBadge, {
      attributes: true,
      attributeFilter: ['hidden'],
      childList: true,
      subtree: true,
      characterData: true,
    });
  }

  function avoidBadge(clientX, clientY) {
    if (!statsBadge || statsBadge.hidden) return;
    if (!badgeRect) badgeRect = statsBadge.getBoundingClientRect();
    const near =
      clientX >= badgeRect.left - BADGE_MARGIN &&
      clientX <= badgeRect.right + BADGE_MARGIN &&
      clientY >= badgeRect.top - BADGE_MARGIN &&
      clientY <= badgeRect.bottom + BADGE_MARGIN;
    statsBadge.classList.toggle('pointer-near', near);
  }

  // Whether a point lies on the mouse pad, whose top corners are elliptical arcs.
  function overMousePad(clientX, clientY) {
    if (!padRect) padRect = mousePad.getBoundingClientRect();
    const rect = padRect;
    let inside = clientX >= rect.left && clientX <= rect.right && clientY >= rect.top && clientY <= rect.bottom;
    if (inside) {
      const rx = Math.min(PAD_CORNER_RADIUS, rect.width / 2);
      const ry = Math.min(PAD_CORNER_RADIUS, rect.height);
      if (clientY < rect.top + ry) {
        const leftCenter = rect.left + rx;
        const rightCenter = rect.right - rx;
        const arcCenterY = rect.top + ry;
        if (clientX < leftCenter) {
          const dx = (clientX - leftCenter) / rx;
          const dy = (clientY - arcCenterY) / ry;
          inside = dx * dx + dy * dy <= 1;
        } else if (clientX > rightCenter) {
          const dx = (clientX - rightCenter) / rx;
          const dy = (clientY - arcCenterY) / ry;
          inside = dx * dx + dy * dy <= 1;
        }
      }
    }
    return inside;
  }

  let pulseTimer = null;
  let hardwarePointer = false;

  function render() {
    if (!pointerEl) return;
    const { frame, viewport: view } = viewport;
    const visible = Boolean(touchUi && !hardwarePointer && touchMode() !== 'direct' && frame && view);
    pointerEl.hidden = !visible;
    if (!visible) {
      mousePad?.classList.remove('pointer-under');
      if (touchUi) statsBadge?.classList.remove('pointer-near');
      return;
    }
    const x = frame.left - view.left + state.pos.x * frame.width;
    const y = frame.top - view.top + state.pos.y * frame.height;
    const zoomLevel = viewport.scale || 1;
    const pointerScale = 0.42 + 0.58 * Math.min(1, Math.max(0, (zoomLevel - 1) / 2));
    pointerEl.style.transform =
      'translate3d(' + x.toFixed(1) + 'px,' + y.toFixed(1) + 'px,0) scale(' + pointerScale.toFixed(3) + ')';
    if (mousePad && !mousePad.hidden) {
      mousePad.classList.toggle('pointer-under', overMousePad(view.left + x, view.top + y));
    }
    avoidBadge(view.left + x, view.top + y);
    if (state.buttons !== 0) {
      clearTimeout(pulseTimer);
      pointerEl.classList.add('pressed');
    } else if (!pulseTimer) {
      pointerEl.classList.remove('pressed');
    }
  }

  // A real mouse or trackpad hides the synthetic pointer until the next touch.
  function noticeHardwarePointer(event) {
    if (event.pointerType === 'mouse' && !hardwarePointer) {
      hardwarePointer = true;
      render();
    }
  }
  if (touchUi) {
    window.addEventListener('pointermove', noticeHardwarePointer, { passive: true });
    window.addEventListener('pointerdown', noticeHardwarePointer, { passive: true });
  }
  if (touchUi && 'onChange' in viewport) viewport.onChange = render;

  return {
    render,
    avoidBadge,
    clearBadgeAvoidance: () => statsBadge?.classList.remove('pointer-near'),
    /** Briefly shows the pressed look for a tap click. */
    pulseClick() {
      if (!pointerEl || pointerEl.hidden) return;
      clearTimeout(pulseTimer);
      pointerEl.classList.add('pressed');
      pulseTimer = setTimeout(() => {
        pulseTimer = null;
        if (state.buttons === 0) pointerEl.classList.remove('pressed');
      }, 95);
    },
    /** Called on touch: brings the synthetic pointer back after hardware pointer use. */
    resumeAfterHardwarePointer() {
      if (hardwarePointer) {
        hardwarePointer = false;
        render();
      }
    },
  };
}
