package dev.polter.viewer

import android.graphics.Rect
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.util.Base64
import android.util.Log
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Native video: the viewer taps the encoded frames of its video and hands them over through
 * the bridge; they are decoded here ([VideoDecoder], on its own thread) onto `surfaceView`,
 * which lies under the WebView and is moved onto the picture's place as the page reports it.
 * The page turns see-through over the picture once told the picture is showing, and back
 * when told it is waiting or failed (web/src/app/native-video.js).
 *
 * Everything here runs on the UI thread except the decoder, which gets frames at once.
 */
class NativeVideo(
    private val surfaceView: SurfaceView,
    /** Sends a JSON message to the page (UI thread). */
    private val send: (JSONObject) -> Unit,
    /** The decoder gave up: the page shows its own picture again. */
    private val onFailed: (String) -> Unit,
) : SurfaceHolder.Callback, VideoDecoder.Events {
    private val thread = HandlerThread("PolterVideo", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
    private val decoding = Handler(thread.looper)
    private val main = Handler(Looper.getMainLooper())
    private val clock = VideoClock()
    private val decoder = VideoDecoder(decoding, clock, this)
    private var placement = VideoPlacement.HIDDEN
    /** Between the page's start and stop. */
    private var running = false

    /** The setting: off removes the surface altogether. */
    var enabled = false
        set(value) {
            if (field == value) return
            field = value
            if (!value) stop()
            surfaceView.visibility = if (value) View.VISIBLE else View.GONE
        }

    init {
        surfaceView.holder.addCallback(this)
        surfaceView.pivotX = 0f
        surfaceView.pivotY = 0f
        surfaceView.visibility = View.GONE
        // The keyboard changes the view's size: the same rectangle needs another scale.
        surfaceView.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> place() }
        place()
    }

    /** A JSON message of native video from the page. */
    fun onMessage(type: String, body: JSONObject) {
        when (type) {
            "video" -> when (body.optString("action")) {
                "start" -> start(body.optString("codec"), body.optInt("width"), body.optInt("height"))
                "stop" -> stop()
            }
            "videoPlace" -> {
                placement = VideoPlacement(
                    body.optDouble("x", 0.0),
                    body.optDouble("y", 0.0),
                    body.optDouble("width", 0.0),
                    body.optDouble("height", 0.0),
                    body.optDouble("dpr", 1.0),
                    body.optBoolean("show") && running,
                )
                place()
            }
            "videoFrame" -> {
                if (!running) return
                val text = body.optString("data")
                val at = System.nanoTime()
                decoding.post {
                    val bytes = runCatching { Base64.decode(text, Base64.DEFAULT) }.getOrNull()
                    if (bytes != null) decoder.onFrame(bytes, at)
                }
            }
            "clockSync" -> {
                clock.set(body.optDouble("offsetMs", Double.NaN), body.optDouble("errorMs", Double.NaN))
                Log.i(TAG, "clock matched: app = page + ${clock.offsetMs} ms, within ±${clock.errorMs} ms")
            }
        }
    }

    /** A packed frame from the page, as bytes. */
    fun onFrame(bytes: ByteArray) {
        if (!running) return
        val at = System.nanoTime()
        decoding.post { decoder.onFrame(bytes, at) }
    }

    private fun start(codec: String, width: Int, height: Int) {
        if (!enabled) {
            send(state("failed").put("reason", "off"))
            return
        }
        running = true
        decoding.post { decoder.start(codec, width, height) }
    }

    /** The page stopped, went away or the setting was turned off. */
    fun stop() {
        clock.clear()
        placement = VideoPlacement.HIDDEN
        place()
        if (!running) return
        running = false
        decoding.post { decoder.stop() }
    }

    fun release() {
        stop()
        surfaceView.holder.removeCallback(this)
        thread.quitSafely()
    }

    // Moves and scales the surface view onto the picture, or out of sight.
    private fun place() {
        val transform = placement.transform(surfaceView.width, surfaceView.height)
        if (transform == null) {
            surfaceView.scaleX = 1f
            surfaceView.scaleY = 1f
            surfaceView.translationX = -2f * maxOf(surfaceView.width, 1)
            surfaceView.translationY = 0f
            surfaceView.clipBounds = null
            return
        }
        surfaceView.translationX = transform.translationX
        surfaceView.translationY = transform.translationY
        surfaceView.scaleX = transform.scaleX
        surfaceView.scaleY = transform.scaleY
        surfaceView.clipBounds = transform.clip?.let { Rect(it[0], it[1], it[2], it[3]) }
    }

    // ---- the surface ----------------------------------------------------------------------------

    override fun surfaceCreated(holder: SurfaceHolder) {
        val surface = holder.surface
        decoding.post { decoder.setSurface(surface) }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    // The decoder must let go of the surface before this returns.
    override fun surfaceDestroyed(holder: SurfaceHolder) {
        val done = CountDownLatch(1)
        decoding.post {
            decoder.setSurface(null)
            done.countDown()
        }
        if (!done.await(SURFACE_WAIT_MS, TimeUnit.MILLISECONDS)) Log.w(TAG, "decoder slow to let go of the surface")
    }

    // ---- from the decoder thread ----------------------------------------------------------------

    private fun state(name: String) = JSONObject().put("type", "video").put("state", name)

    private fun toPage(body: JSONObject) {
        main.post { if (running || body.optString("state") == "failed") send(body) }
    }

    override fun showing() = toPage(state("showing"))

    override fun waiting() = toPage(state("waiting"))

    override fun failed(reason: String) {
        toPage(state("failed").put("reason", reason))
        main.post {
            running = false
            placement = VideoPlacement.HIDDEN
            place()
            onFailed(reason)
        }
    }

    override fun needKeyframe() = toPage(JSONObject().put("type", "video").put("need", "keyframe"))

    override fun stats(reading: VideoStats.Reading) {
        val body = JSONObject()
            .put("type", "videoStats")
            .put("decoded", reading.decoded)
            .put("rendered", reading.rendered)
            .put("released", reading.released)
            .put("dropped", reading.dropped)
        fun put(key: String, value: Double?) {
            if (value != null && value.isFinite()) body.put(key, value)
        }
        put("decodeMs", reading.decodeMs)
        put("worstDecodeMs", reading.worstDecodeMs)
        put("toScreenMs", reading.toScreenMs)
        put("toReleaseMs", reading.toReleaseMs)
        put("tapToScreenMs", reading.tapToScreenMs)
        put("bridgeMs", reading.bridgeMs)
        put("syncErrorMs", clock.errorMs)
        toPage(body)
    }

    companion object {
        const val TAG = VideoDecoder.TAG
        private const val SURFACE_WAIT_MS = 1000L
    }
}
