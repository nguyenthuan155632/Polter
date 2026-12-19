package dev.polter.viewer

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.os.Build

/** Which decoder to use for native video, and how big a picture to let it expect. */
object DecoderChoice {
    /** A decoder as listed, with what matters for choosing it. */
    class Candidate(val name: String, val hardware: Boolean, val lowLatency: Boolean, val secure: Boolean)

    /**
     * The order to try decoders in: hardware ones that advertise low latency first, then other
     * hardware ones, then software. Secure (DRM) decoders are never used.
     */
    fun rank(candidates: List<Candidate>): List<String> =
        candidates
            .filter { !it.secure }
            .sortedByDescending { (if (it.hardware) 2 else 0) + (if (it.lowLatency) 1 else 0) }
            .map { it.name }

    /**
     * The largest picture to configure for, so a size change in the stream (a window resized,
     * the whole display at the lock screen) needs no new decoder: a square of the longer side,
     * at least 1920, in 16-pixel steps; the picture's own size when the square is too big for
     * the decoder; null when not even that is supported.
     */
    fun maxSize(width: Int, height: Int, supported: (Int, Int) -> Boolean): Pair<Int, Int>? {
        val side = (maxOf(width, height, 1920) + 15) / 16 * 16
        if (supported(side, side)) return side to side
        if (width > 0 && height > 0 && supported(width, height)) return width to height
        return null
    }

    /** Input buffer size to ask for: room for a large key frame of such a picture. */
    fun inputSize(maxWidth: Int, maxHeight: Int, frameBytes: Int): Int =
        maxOf(1 shl 20, maxWidth * maxHeight / 2, frameBytes * 2)

    /** The decoders of this phone for `mime`, best first. */
    fun decodersFor(mime: String): List<String> {
        val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        val candidates = infos.filter { info ->
            !info.isEncoder && info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }.map { info ->
            val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull()
            Candidate(
                name = info.name,
                hardware = isHardware(info),
                lowLatency = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                    caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency) == true,
                secure = info.name.endsWith(".secure") ||
                    caps?.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_SecurePlayback) == true &&
                    caps.isFeatureRequired(MediaCodecInfo.CodecCapabilities.FEATURE_SecurePlayback),
            )
        }
        return rank(candidates)
    }

    private fun isHardware(info: MediaCodecInfo): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) return info.isHardwareAccelerated
        val name = info.name.lowercase()
        return !name.startsWith("omx.google.") && !name.startsWith("c2.android.") && !name.contains(".sw.")
    }
}
