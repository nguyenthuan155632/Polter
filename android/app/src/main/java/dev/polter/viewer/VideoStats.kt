package dev.polter.viewer

/**
 * Native video figures between two readings (about one a second): frames decoded, rendered
 * and dropped, decode time (input queued to output available), and the time from a frame's
 * arrival on the page to the screen.
 */
class VideoStats {
    class Reading(
        val decoded: Int,
        /** Frames the screen confirmed (frame rendered callbacks). */
        val rendered: Int,
        /** Frames handed to the screen; used where the device does not confirm them. */
        val released: Int,
        val dropped: Int,
        val decodeMs: Double?,
        val worstDecodeMs: Double?,
        /** Arrival of the frame's last packet on the page to the screen. */
        val toScreenMs: Double?,
        /** The page taking the frame to the screen. */
        val tapToScreenMs: Double?,
        /** Arrival on the page to the frame's hand-over to the screen. */
        val toReleaseMs: Double?,
        /** The page taking the frame to this app receiving it. */
        val bridgeMs: Double?,
    ) {
        fun describe(syncErrorMs: Double?): String {
            fun ms(value: Double?) = value?.let { String.format(java.util.Locale.ROOT, "%.1f", it) } ?: "-"
            return "stats decoded=$decoded released=$released rendered=$rendered dropped=$dropped " +
                "decode=${ms(decodeMs)}/${ms(worstDecodeMs)}ms toScreen=${ms(toScreenMs)}ms toRelease=${ms(toReleaseMs)}ms " +
                "tapToScreen=${ms(tapToScreenMs)}ms bridge=${ms(bridgeMs)}ms sync±${ms(syncErrorMs)}ms"
        }
    }

    private class Mean {
        var count = 0
        var sum = 0.0
        var largest = 0.0
        fun add(value: Double) {
            count += 1
            sum += value
            if (value > largest) largest = value
        }
        fun mean() = if (count > 0) sum / count else null
        fun worst() = if (count > 0) largest else null
    }

    private var decoded = 0
    private var rendered = 0
    private var released = 0
    private var dropped = 0
    private var decode = Mean()
    private var toScreen = Mean()
    private var tapToScreen = Mean()
    private var toRelease = Mean()
    private var bridge = Mean()

    fun decoded(decodeNanos: Long?) {
        decoded += 1
        if (decodeNanos != null && decodeNanos >= 0) decode.add(decodeNanos / 1e6)
    }

    /** A frame reached the screen at `shownNanos`; the other times are System.nanoTime() or null. */
    fun rendered(shownNanos: Long, receivedNanos: Long?, tappedNanos: Long?) {
        rendered += 1
        // A frame "shown" before it arrived means the clocks were not matched well: left out.
        if (receivedNanos != null && shownNanos >= receivedNanos) toScreen.add((shownNanos - receivedNanos) / 1e6)
        if (tappedNanos != null && shownNanos >= tappedNanos) tapToScreen.add((shownNanos - tappedNanos) / 1e6)
    }

    /** A decoded frame was handed to the screen at `releasedNanos`. */
    fun released(releasedNanos: Long, receivedNanos: Long?) {
        released += 1
        if (receivedNanos != null && releasedNanos >= receivedNanos) toRelease.add((releasedNanos - receivedNanos) / 1e6)
    }

    fun bridged(tappedNanos: Long?, arrivedNanos: Long) {
        if (tappedNanos != null && arrivedNanos >= tappedNanos) bridge.add((arrivedNanos - tappedNanos) / 1e6)
    }

    fun dropped(count: Int = 1) {
        dropped += count
    }

    /** The figures since the last read, and a fresh start. */
    fun read(): Reading {
        val reading = Reading(
            decoded, rendered, released, dropped,
            decode.mean(), decode.worst(), toScreen.mean(), tapToScreen.mean(), toRelease.mean(), bridge.mean(),
        )
        decoded = 0
        rendered = 0
        released = 0
        dropped = 0
        decode = Mean()
        toScreen = Mean()
        tapToScreen = Mean()
        toRelease = Mean()
        bridge = Mean()
        return reading
    }
}
