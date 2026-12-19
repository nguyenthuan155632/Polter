package dev.polter.viewer

/**
 * Maps the page's performance.now() to System.nanoTime(). The page measures the offset with
 * round trips through the bridge (app time = page time + offsetMs) and says how far off it
 * may be (half the shortest round trip).
 */
class VideoClock {
    @Volatile
    var offsetMs: Double? = null
        private set

    @Volatile
    var errorMs: Double? = null
        private set

    fun set(offsetMs: Double, errorMs: Double) {
        if (!offsetMs.isFinite() || !errorMs.isFinite() || errorMs < 0) return
        this.offsetMs = offsetMs
        this.errorMs = errorMs
    }

    fun clear() {
        offsetMs = null
        errorMs = null
    }

    /** A page time as System.nanoTime(), or null before the clocks were matched. */
    fun toNanos(pageMs: Double): Long? {
        val offset = offsetMs ?: return null
        if (!pageMs.isFinite() || pageMs <= 0) return null
        return ((pageMs + offset) * 1_000_000.0).toLong()
    }

    companion object {
        /** This app's clock in milliseconds, as the page's clock pings are answered with. */
        fun nowMs(nanos: Long = System.nanoTime()): Double = nanos / 1_000_000.0
    }
}
