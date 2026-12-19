package dev.polter.viewer

import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * The 32-byte little-endian header the viewer puts in front of each encoded video frame it
 * hands over (web/src/transport/video-frame-header.js has the same layout):
 *
 *   0 u8 version (1) · 1 u8 codec (1 H.264, 2 H.265) · 2 u8 flags (1 key, 2 receive time known)
 *   3 u8 payload type · 4 u32 RTP timestamp · 8 u16 width · 10 u16 height · 12 u32 sequence
 *   16 f64 received (page ms) · 24 f64 tapped (page ms) · 32.. the frame, Annex B
 */
class FrameHeader(
    val codec: Int,
    val key: Boolean,
    val receiveTimeKnown: Boolean,
    val payloadType: Int,
    val rtpTimestamp: Long,
    val width: Int,
    val height: Int,
    val seq: Long,
    val receivedMs: Double,
    val tappedMs: Double,
) {
    /** The MediaCodec type of the codec, or null for one this app does not decode. */
    val mime: String?
        get() = when (codec) {
            CODEC_H264 -> "video/avc"
            CODEC_H265 -> "video/hevc"
            else -> null
        }

    companion object {
        const val SIZE = 32
        const val VERSION = 1
        const val CODEC_H264 = 1
        const val CODEC_H265 = 2

        /** Reads the header of a packed frame; null when the bytes are not one. */
        fun parse(bytes: ByteArray): FrameHeader? {
            if (bytes.size < SIZE) return null
            val buffer = ByteBuffer.wrap(bytes, 0, SIZE).order(ByteOrder.LITTLE_ENDIAN)
            if (buffer.get(0).toInt() and 0xff != VERSION) return null
            val flags = buffer.get(2).toInt() and 0xff
            return FrameHeader(
                codec = buffer.get(1).toInt() and 0xff,
                key = flags and 1 != 0,
                receiveTimeKnown = flags and 2 != 0,
                payloadType = buffer.get(3).toInt() and 0xff,
                rtpTimestamp = buffer.getInt(4).toLong() and 0xffffffffL,
                width = buffer.getShort(8).toInt() and 0xffff,
                height = buffer.getShort(10).toInt() and 0xffff,
                seq = buffer.getInt(12).toLong() and 0xffffffffL,
                receivedMs = buffer.getDouble(16),
                tappedMs = buffer.getDouble(24),
            )
        }

        /** Whether `next` follows `last` with no frame missing in between (the sequence wraps). */
        fun follows(last: Long?, next: Long): Boolean = last == null || next == ((last + 1) and 0xffffffffL)
    }
}
