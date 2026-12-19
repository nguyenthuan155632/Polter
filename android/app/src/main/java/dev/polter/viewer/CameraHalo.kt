package dev.polter.viewer

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.os.SystemClock
import android.view.View
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin
import kotlin.math.PI

/**
 * A turning flower round the front camera's cut-out while a job runs on the remote screen.
 * Its petals keep changing (four drops, eight thin spokes, a six-pointed star, six and eight
 * full drops, and back), each look growing out of the camera as the last shrinks into it, over
 * a ring of small buds turning the other way. It fades away when the screen goes quiet. Without a cut-out nothing is
 * drawn.
 */
class CameraHalo(context: Context) : View(context) {
    /** One look of the flower: how many petals, their length and width in dp, and their cut. */
    private class Bloom(val petals: Int, val length: Float, val width: Float, val pointed: Boolean = false)

    private val density = resources.displayMetrics.density
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = PETAL_COLOR
    }
    private val ring = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = PETAL_COLOR
    }
    private val petal = Path()
    private var hole: Rect? = null
    private var working = false
    /** 0 hidden .. 1 fully shown; moves towards `working` a little each frame. */
    private var shown = 0f
    private var lastFrame = 0L
    private var startedAt = 0L

    init {
        isClickable = false
        isFocusable = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    /** Where the camera is, in this view's pixels, or null when the screen has no cut-out. */
    fun setHole(rect: Rect?) {
        if (rect == hole) return
        hole = rect?.let { Rect(it) }
        invalidate()
    }

    fun setWorking(on: Boolean) {
        if (on == working) return
        working = on
        lastFrame = 0L
        if (on && shown <= 0f) startedAt = SystemClock.uptimeMillis()
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        val rect = hole ?: return
        val now = SystemClock.uptimeMillis()
        val step = if (lastFrame == 0L) 0f else min(64L, now - lastFrame) / FADE_MS
        lastFrame = now
        shown = if (working) min(1f, shown + step) else max(0f, shown - step)
        if (shown <= 0f && !working) {
            lastFrame = 0L
            return
        }
        val elapsed = now - startedAt
        val inner = min(rect.width(), rect.height()) / 2f + 4f * density
        val seconds = elapsed / 1000f
        // Each look holds, then hands over to the next: the old petals shrink back into the
        // camera while the new ones grow out of it, and the whole flower spins a little faster.
        val phase = (elapsed % BLOOM_MS) / BLOOM_MS.toFloat()
        val change = eased(max(0f, (phase - HOLD_SHARE) / (1f - HOLD_SHARE)))
        val index = (elapsed / BLOOM_MS).toInt()
        val spin = seconds * SPIN_DEGREES + (index + change) * CHANGE_TWIST

        canvas.save()
        canvas.translate(rect.exactCenterX(), rect.exactCenterY())

        // A faint ring that breathes with the flower.
        ring.strokeWidth = (1.5f + 1.5f * sin(seconds * 2.4f)) * density + 2f * density
        ring.alpha = (shown * (26 + 22 * sin(seconds * 2.4f))).toInt().coerceIn(0, 255)
        canvas.drawCircle(0f, 0f, inner + 1.5f * density, ring)

        // Small buds between the petals, turning the other way.
        drawBloom(canvas, BUDS, inner, 0.7f + 0.3f * sin(seconds * 3.1f), 0.5f * shown, -spin * 1.6f, seconds, PALE)

        if (change < 1f) drawBloom(canvas, lookAt(index), inner, 1f - change, shown * (1f - change), spin, seconds, PETAL_COLOR)
        if (change > 0f) drawBloom(canvas, lookAt(index + 1), inner, change, shown * change, spin + CHANGE_TWIST * 0.5f, seconds, PETAL_COLOR)
        canvas.restore()
        postInvalidateOnAnimation()
    }

    // The looks run up the list and back down, like a spinner going to and fro.
    private fun lookAt(index: Int): Bloom {
        val turn = index % (2 * BLOOMS.size - 2)
        return BLOOMS[if (turn < BLOOMS.size) turn else 2 * BLOOMS.size - 2 - turn]
    }

    // One flower at `open` (0 closed .. 1 full) and `alpha` (0..1), turned by `degrees`. A slow
    // wave runs round its petals, so they are never all the same length.
    private fun drawBloom(canvas: Canvas, bloom: Bloom, inner: Float, open: Float, alpha: Float, degrees: Float, seconds: Float, color: Int) {
        if (open <= 0f || alpha <= 0f) return
        paint.color = color
        paint.alpha = (255 * alpha).toInt().coerceIn(0, 255)
        canvas.save()
        canvas.rotate(degrees - 90f)
        for (i in 0 until bloom.petals) {
            val wave = 0.84f + 0.16f * sin(seconds * 5.2f - i * (2f * PI.toFloat() / bloom.petals) * 2f)
            val length = bloom.length * density * (0.15f + 0.85f * open) * wave
            val half = bloom.width * density / 2f * (0.35f + 0.65f * open)
            shapePetal(inner, length, half, bloom.pointed)
            canvas.drawPath(petal, paint)
            canvas.rotate(360f / bloom.petals)
        }
        canvas.restore()
    }

    // A petal lying along the x axis from `inner` outwards: a drop that is narrow at the camera
    // and round at its tip, or, pointed, a wedge that is wide at the camera and ends in a point.
    private fun shapePetal(inner: Float, length: Float, half: Float, pointed: Boolean) {
        val tip = inner + length
        petal.rewind()
        if (pointed) {
            petal.moveTo(inner, -half)
            petal.lineTo(tip, 0f)
            petal.lineTo(inner, half)
        } else {
            petal.moveTo(inner, 0f)
            petal.cubicTo(inner + length * 0.55f, -half * 0.35f, tip - half, -half, tip, -half * 0.6f)
            petal.quadTo(tip + half * 0.7f, 0f, tip, half * 0.6f)
            petal.cubicTo(tip - half, half, inner + length * 0.55f, half * 0.35f, inner, 0f)
        }
        petal.close()
    }

    private fun eased(t: Float) = t * t * (3f - 2f * t)

    private companion object {
        const val PETAL_COLOR = 0xFFD97757.toInt()
        const val FADE_MS = 350f
        /** How long one look of the flower lasts. */
        const val BLOOM_MS = 850L
        /** Share of a look before it starts to hand over to the next. */
        const val HOLD_SHARE = 0.45f
        /** The flower's steady turning, in degrees a second, and the extra twist of each change. */
        const val SPIN_DEGREES = 48f
        const val CHANGE_TWIST = 40f
        const val PALE = 0xFFF2B8A0.toInt()
        val BUDS = Bloom(petals = 12, length = 3.2f, width = 2.2f)

        val BLOOMS = listOf(
            Bloom(petals = 4, length = 4f, width = 3f),
            Bloom(petals = 4, length = 10f, width = 5f),
            Bloom(petals = 8, length = 10f, width = 2.4f),
            Bloom(petals = 6, length = 10f, width = 6f, pointed = true),
            Bloom(petals = 6, length = 11f, width = 5.5f),
            Bloom(petals = 8, length = 11f, width = 5f),
        )
    }
}
