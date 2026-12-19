package dev.polter.viewer

import kotlin.math.max
import kotlin.math.min

/**
 * Where the native picture goes. The page sends the picture's rectangle in CSS pixels of the
 * WebView with its devicePixelRatio; the surface view lies under the WebView at the same
 * origin and size, and is moved and scaled onto that rectangle by its view transform alone
 * (pivot 0,0), so following a pinch or the keyboard lift never lays anything out again.
 */
data class VideoPlacement(
    val x: Double,
    val y: Double,
    val width: Double,
    val height: Double,
    val dpr: Double,
    val show: Boolean,
) {
    /** The view properties for a surface view of `viewWidth` x `viewHeight` pixels. */
    class Transform(
        val translationX: Float,
        val translationY: Float,
        val scaleX: Float,
        val scaleY: Float,
        /** Visible part in the view's own (unscaled) coordinates: left, top, right, bottom. */
        val clip: IntArray?,
    )

    /** Null while there is nothing to show or the view has no size yet. */
    fun transform(viewWidth: Int, viewHeight: Int): Transform? {
        if (!show || viewWidth <= 0 || viewHeight <= 0 || width <= 0 || height <= 0 || dpr <= 0) return null
        val left = x * dpr
        val top = y * dpr
        val right = (x + width) * dpr
        val bottom = (y + height) * dpr
        val scaleX = (right - left) / viewWidth
        val scaleY = (bottom - top) / viewHeight
        // Only what lies over the WebView (same bounds as the view at rest) is kept.
        val visibleLeft = max(left, 0.0)
        val visibleTop = max(top, 0.0)
        val visibleRight = min(right, viewWidth.toDouble())
        val visibleBottom = min(bottom, viewHeight.toDouble())
        if (visibleRight <= visibleLeft || visibleBottom <= visibleTop) return null
        val clipped = visibleLeft > left || visibleTop > top || visibleRight < right || visibleBottom < bottom
        val clip = if (!clipped) null else intArrayOf(
            ((visibleLeft - left) / scaleX).toInt(),
            ((visibleTop - top) / scaleY).toInt(),
            kotlin.math.ceil((visibleRight - left) / scaleX).toInt(),
            kotlin.math.ceil((visibleBottom - top) / scaleY).toInt(),
        )
        return Transform(left.toFloat(), top.toFloat(), scaleX.toFloat(), scaleY.toFloat(), clip)
    }

    companion object {
        val HIDDEN = VideoPlacement(0.0, 0.0, 0.0, 0.0, 1.0, false)
    }
}
