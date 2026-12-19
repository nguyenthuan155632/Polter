package dev.polter.viewer

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer

/**
 * Decodes the tapped frames with MediaCodec straight onto the surface under the WebView, each
 * output frame handed to the screen the moment it is ready. Lives on its own thread: every
 * method, and every codec callback, runs on `handler`'s looper.
 *
 * It starts only at a key frame, and after a gap in the frames' sequence, a decoder error or
 * a new surface it waits for the next key frame (and asks for one). It gives up, and tells
 * [Events.failed], when no decoder can be made, nothing comes out within [NO_OUTPUT_MS] of the
 * first key frame, or errors keep coming.
 */
class VideoDecoder(private val handler: Handler, private val clock: VideoClock, private val events: Events) {
    /** Called on the decoder thread. */
    interface Events {
        fun showing()
        fun waiting()
        fun failed(reason: String)
        fun needKeyframe()
        fun stats(reading: VideoStats.Reading)
    }

    private class Frame(val header: FrameHeader, val bytes: ByteArray, val arrivedNanos: Long) {
        var queuedNanos = 0L
    }

    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var codecMime: String? = null
    private var maxWidth = 0
    private var maxHeight = 0
    /** A frame did not fit the decoder's input buffers: the next key frame gets a new decoder. */
    private var reopen = false
    private var inputSize = 0

    private var active = false
    private var failed = false
    private var waitingForKey = true
    private var lastSeq: Long? = null
    private var showing = false
    /** When the first key frame went in while nothing was shown yet. */
    private var firstKeyAt: Long? = null
    private var lastKeyAsk = 0L
    private val errors = ArrayDeque<Long>()

    private val pending = ArrayDeque<Frame>()
    private val freeInputs = ArrayDeque<Int>()
    /** Frames in the decoder, by presentation time. */
    private val inFlight = object : LinkedHashMap<Long, Frame>() {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Long, Frame>?) = size > MAX_IN_FLIGHT
    }
    private var lastPts = 0L
    private val stats = VideoStats()
    private var ticking = false

    /** A new stream: wait for its first key frame. */
    fun start(codecName: String, width: Int, height: Int) {
        Log.i(TAG, "start codec=$codecName ${width}x$height surface=${surface != null}")
        active = true
        failed = false
        resetStream()
        if (!ticking) {
            ticking = true
            handler.postDelayed(::tick, STATS_MS)
        }
    }

    fun stop() {
        if (active) Log.i(TAG, "stop")
        active = false
        releaseCodec()
        resetStream()
    }

    fun setSurface(next: Surface?) {
        if (next === surface) return
        surface = next
        Log.i(TAG, if (next != null) "surface ready" else "surface gone")
        releaseCodec()
        waitingForKey = true
        if (showing) {
            showing = false
            events.waiting()
        }
        if (next != null && active && !failed) askKeyframe()
    }

    /** One packed frame from the page; `arrivedNanos` is when the bridge handed it over. */
    fun onFrame(bytes: ByteArray, arrivedNanos: Long) {
        if (!active || failed) return
        val header = FrameHeader.parse(bytes) ?: return
        stats.bridged(clock.toNanos(header.tappedMs), arrivedNanos)
        val gap = !FrameHeader.follows(lastSeq, header.seq)
        val lastSeen = lastSeq
        lastSeq = header.seq
        val mime = header.mime
        if (mime == null) {
            fail("unsupported-codec")
            return
        }
        if (surface == null) {
            stats.dropped()
            waitingForKey = true
            return
        }
        if (gap && !header.key && !waitingForKey) {
            Log.w(TAG, "gap: frame $lastSeen then ${header.seq}, waiting for a key frame")
            waitingForKey = true
        }
        if (waitingForKey && !header.key) {
            stats.dropped()
            askKeyframe()
            return
        }
        if (header.key) {
            if (needsNewCodec(mime, header, bytes.size - FrameHeader.SIZE) && !openCodec(mime, header, bytes)) return
            waitingForKey = false
            if (!showing && firstKeyAt == null) {
                val at = System.nanoTime()
                firstKeyAt = at
                handler.postDelayed({ checkOutput(at) }, NO_OUTPUT_MS)
            }
        }
        if (pending.size >= MAX_PENDING) {
            // The decoder is not taking frames: start again from a key frame.
            Log.w(TAG, "decoder behind by ${pending.size} frames, waiting for a key frame")
            stats.dropped(pending.size)
            pending.clear()
            if (!header.key) {
                waitingForKey = true
                stats.dropped()
                askKeyframe()
                return
            }
        }
        pending.addLast(Frame(header, bytes, arrivedNanos))
        feed()
    }

    private fun resetStream() {
        pending.clear()
        inFlight.clear()
        waitingForKey = true
        lastSeq = null
        showing = false
        firstKeyAt = null
        errors.clear()
    }

    private fun needsNewCodec(mime: String, header: FrameHeader, size: Int): Boolean =
        codec == null || reopen || mime != codecMime ||
            header.width > maxWidth || header.height > maxHeight || size > inputSize

    // ---- making the decoder -----------------------------------------------------------------

    private fun openCodec(mime: String, header: FrameHeader, bytes: ByteArray): Boolean {
        releaseCodec()
        reopen = false
        val target = surface ?: return false
        val hevc = mime == MediaFormat.MIMETYPE_VIDEO_HEVC
        val width = header.width.takeIf { it > 0 } ?: 1920
        val height = header.height.takeIf { it > 0 } ?: 1080
        val csd = AnnexB.codecData(bytes, FrameHeader.SIZE, hevc)
        if (csd.isEmpty()) Log.w(TAG, "key frame without parameter sets; configuring without codec data")
        val names = runCatching { DecoderChoice.decodersFor(mime) }.getOrDefault(emptyList())
        for (name in names) {
            for (attempt in 0..2) {
                val made = runCatching { MediaCodec.createByCodecName(name) }.getOrNull() ?: break
                try {
                    val caps = made.codecInfo.getCapabilitiesForType(mime).videoCapabilities
                    val max = DecoderChoice.maxSize(width, height) { w, h -> caps?.isSizeSupported(w, h) == true }
                    val input = DecoderChoice.inputSize(max?.first ?: width, max?.second ?: height, bytes.size)
                    val format = formatFor(mime, name, width, height, max, input, csd, attempt)
                    made.setCallback(callback, handler)
                    made.configure(format, target, null, 0)
                    made.setVideoScalingMode(MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT)
                    made.setOnFrameRenderedListener(rendered, handler)
                    made.start()
                    codec = made
                    codecMime = mime
                    maxWidth = max?.first ?: width
                    maxHeight = max?.second ?: height
                    inputSize = input
                    Log.i(
                        TAG,
                        "decoder $name ${width}x$height max ${maxWidth}x$maxHeight input $input " +
                            "attempt $attempt csd ${csd.size}",
                    )
                    return true
                } catch (e: Exception) {
                    Log.w(TAG, "decoder $name attempt $attempt refused: $e")
                    runCatching { made.release() }
                }
            }
        }
        fail("no-decoder")
        return false
    }

    /**
     * The format for one attempt. 0: everything for low latency, including vendor keys; 1: the
     * standard low-latency key and the size limits only; 2: the bare minimum.
     */
    private fun formatFor(
        mime: String,
        name: String,
        width: Int,
        height: Int,
        max: Pair<Int, Int>?,
        input: Int,
        csd: List<ByteArray>,
        attempt: Int,
    ): MediaFormat {
        val format = MediaFormat.createVideoFormat(mime, width, height)
        csd.forEachIndexed { index, data -> format.setByteBuffer("csd-$index", ByteBuffer.wrap(data)) }
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, input)
        if (attempt <= 1) {
            if (max != null) {
                format.setInteger(MediaFormat.KEY_MAX_WIDTH, max.first)
                format.setInteger(MediaFormat.KEY_MAX_HEIGHT, max.second)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        if (attempt == 0) {
            format.setInteger(MediaFormat.KEY_PRIORITY, 0)
            format.setFloat(MediaFormat.KEY_OPERATING_RATE, OPERATING_RATE)
            val lower = name.lowercase()
            if (lower.startsWith("c2.qti") || lower.startsWith("omx.qcom")) {
                format.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                // Frames out in the order they went in: no waiting for a later frame to settle the order.
                format.setInteger("vendor.qti-ext-dec-picture-order.enable", 1)
            }
            if (lower.startsWith("c2.exynos") || lower.startsWith("omx.exynos")) {
                format.setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
            }
        }
        return format
    }

    private fun releaseCodec() {
        val old = codec ?: return
        codec = null
        codecMime = null
        freeInputs.clear()
        pending.clear()
        inFlight.clear()
        runCatching { old.stop() }
        runCatching { old.release() }
    }

    // ---- feeding and showing ----------------------------------------------------------------

    private fun feed() {
        val decoder = codec ?: return
        while (pending.isNotEmpty() && freeInputs.isNotEmpty()) {
            val index = freeInputs.removeFirst()
            val frame = pending.removeFirst()
            try {
                val buffer = decoder.getInputBuffer(index) ?: continue
                val size = frame.bytes.size - FrameHeader.SIZE
                if (size > buffer.capacity()) {
                    Log.w(TAG, "frame of $size bytes exceeds the input buffer (${buffer.capacity()}), new decoder at the next key frame")
                    freeInputs.addFirst(index)
                    stats.dropped(1 + pending.size)
                    pending.clear()
                    reopen = true
                    waitingForKey = true
                    askKeyframe()
                    return
                }
                buffer.clear()
                buffer.put(frame.bytes, FrameHeader.SIZE, size)
                val pts = maxOf(lastPts + 1, System.nanoTime() / 1000)
                lastPts = pts
                frame.queuedNanos = System.nanoTime()
                inFlight[pts] = frame
                decoder.queueInputBuffer(index, 0, size, pts, if (frame.header.key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
            } catch (e: IllegalStateException) {
                trouble(e)
                return
            }
        }
    }

    private val callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(source: MediaCodec, index: Int) {
            if (source !== codec) return
            freeInputs.addLast(index)
            feed()
        }

        override fun onOutputBufferAvailable(source: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            if (source !== codec) return
            val now = System.nanoTime()
            val frame = inFlight[info.presentationTimeUs]
            try {
                if (info.size <= 0 && info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) {
                    source.releaseOutputBuffer(index, false)
                    return
                }
                // Now, not at any presentation time: the screen takes the newest frame at its next refresh.
                source.releaseOutputBuffer(index, now)
            } catch (e: IllegalStateException) {
                trouble(e)
                return
            }
            stats.decoded(frame?.let { now - it.queuedNanos })
            stats.released(now, frame?.let { clock.toNanos(it.header.receivedMs) })
            if (!showing) {
                showing = true
                val since = firstKeyAt?.let { (now - it) / 1e6 }
                firstKeyAt = null
                Log.i(TAG, "showing: first frame out ${since?.let { String.format(java.util.Locale.ROOT, "%.1f", it) } ?: "?"} ms after its key frame went in")
                events.showing()
            }
        }

        override fun onError(source: MediaCodec, e: MediaCodec.CodecException) {
            if (source !== codec) return
            trouble(e)
        }

        override fun onOutputFormatChanged(source: MediaCodec, format: MediaFormat) {
            if (source !== codec) return
            Log.i(TAG, "output format $format")
        }
    }

    private val rendered = MediaCodec.OnFrameRenderedListener { source, pts, nanos ->
        if (source !== codec) return@OnFrameRenderedListener
        val frame = inFlight.remove(pts) ?: return@OnFrameRenderedListener
        stats.rendered(nanos, clock.toNanos(frame.header.receivedMs), clock.toNanos(frame.header.tappedMs))
    }

    // ---- trouble ----------------------------------------------------------------------------

    private fun trouble(e: Exception) {
        Log.w(TAG, "decoder error: $e")
        val now = System.nanoTime()
        errors.addLast(now)
        while (errors.isNotEmpty() && now - errors.first() > ERROR_WINDOW_NS) errors.removeFirst()
        if (errors.size >= MAX_ERRORS) {
            fail("errors")
            return
        }
        releaseCodec()
        waitingForKey = true
        if (showing) {
            showing = false
            events.waiting()
        }
        askKeyframe()
    }

    private fun checkOutput(keyAt: Long) {
        if (!active || failed || showing || firstKeyAt != keyAt) return
        fail("no-output")
    }

    private fun fail(reason: String) {
        if (failed) return
        Log.w(TAG, "failed: $reason")
        failed = true
        releaseCodec()
        resetStream()
        events.failed(reason)
    }

    private fun askKeyframe() {
        val now = System.nanoTime()
        if (now - lastKeyAsk < KEY_ASK_GAP_NS) return
        lastKeyAsk = now
        Log.i(TAG, "asking for a key frame")
        events.needKeyframe()
    }

    private fun tick() {
        if (!active) {
            ticking = false
            return
        }
        val reading = stats.read()
        if (reading.decoded > 0 || reading.dropped > 0) {
            Log.i(TAG, reading.describe(clock.errorMs))
            events.stats(reading)
        }
        handler.postDelayed(::tick, STATS_MS)
    }

    companion object {
        const val TAG = "PolterVideo"
        private const val STATS_MS = 1000L
        private const val NO_OUTPUT_MS = 2000L
        private const val MAX_PENDING = 30
        private const val MAX_IN_FLIGHT = 240
        private const val MAX_ERRORS = 3
        private const val ERROR_WINDOW_NS = 10_000_000_000L
        private const val KEY_ASK_GAP_NS = 1_000_000_000L
        private const val OPERATING_RATE = 240f
    }
}
