package dev.polter.viewer

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class NativeVideoLogicTest {
    // The same frame the web test packs (web/tests/native-video.test.mjs).
    private fun packed(payload: ByteArray, key: Boolean = true, seq: Long = 7): ByteArray {
        val buffer = ByteBuffer.allocate(FrameHeader.SIZE + payload.size).order(ByteOrder.LITTLE_ENDIAN)
        buffer.put(1).put(2).put(((if (key) 1 else 0) or 2).toByte()).put(96.toByte())
        buffer.putInt(0x01020304).putShort(968.toShort()).putShort(2030.toShort()).putInt(seq.toInt())
        buffer.putDouble(1234.5).putDouble(1236.25).put(payload)
        return buffer.array()
    }

    @Test
    fun headerIsReadAsThePagePacksIt() {
        val header = FrameHeader.parse(packed(byteArrayOf(0, 0, 0, 1, 0x40)))!!
        assertEquals(FrameHeader.CODEC_H265, header.codec)
        assertEquals("video/hevc", header.mime)
        assertTrue(header.key)
        assertTrue(header.receiveTimeKnown)
        assertEquals(96, header.payloadType)
        assertEquals(0x01020304L, header.rtpTimestamp)
        assertEquals(968, header.width)
        assertEquals(2030, header.height)
        assertEquals(7L, header.seq)
        assertEquals(1234.5, header.receivedMs, 0.0)
        assertEquals(1236.25, header.tappedMs, 0.0)
        assertNull(FrameHeader.parse(ByteArray(8)))
        assertNull(FrameHeader.parse(ByteArray(40).also { it[0] = 9 }))
    }

    @Test
    fun sequenceGapsAreSeenAndTheCounterWraps() {
        assertTrue(FrameHeader.follows(null, 5))
        assertTrue(FrameHeader.follows(5, 6))
        assertFalse(FrameHeader.follows(5, 7))
        assertFalse(FrameHeader.follows(5, 0))
        assertTrue(FrameHeader.follows(0xffffffffL, 0))
    }

    @Test
    fun parameterSetsBecomeCodecData() {
        val hevc = byteArrayOf(
            0, 0, 0, 1, 0x40, 1, 9, // VPS (type 32)
            0, 0, 0, 1, 0x42, 1, 8, // SPS (33)
            0, 0, 1, 0x44, 1, 7, // PPS (34), three-byte start code
            0, 0, 0, 1, 0x26, 1, 5, 5, // IDR slice (19)
        )
        val types = AnnexB.units(hevc, 0, hevc = true).map { it.type }
        assertEquals(listOf(32, 33, 34, 19), types)
        val csd = AnnexB.codecData(hevc, 0, hevc = true)
        assertEquals(1, csd.size)
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x40, 1, 9, 0, 0, 0, 1, 0x42, 1, 8, 0, 0, 0, 1, 0x44, 1, 7), csd[0])

        val avc = byteArrayOf(0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9)
        val avcCsd = AnnexB.codecData(avc, 0, hevc = false)
        assertEquals(2, avcCsd.size)
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x67, 1, 2), avcCsd[0])
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x68, 3), avcCsd[1])
        assertTrue(AnnexB.codecData(byteArrayOf(0, 0, 0, 1, 0x41, 9), 0, hevc = false).isEmpty())
    }

    @Test
    fun placementMovesAndScalesTheViewOntoThePicture() {
        // 400 x 863 CSS px at 2.625 on a 1080 x 2400 view.
        val transform = VideoPlacement(0.0, 40.0, 400.0, 863.0, 2.625, true).transform(1080, 2400)!!
        assertEquals(0f, transform.translationX, 0.001f)
        assertEquals(105f, transform.translationY, 0.001f)
        assertEquals(400 * 2.625f / 1080, transform.scaleX, 0.0001f)
        assertEquals(863 * 2.625f / 2400, transform.scaleY, 0.0001f)
        assertNull(transform.clip)
        assertNull(VideoPlacement.HIDDEN.transform(1080, 2400))
        assertNull(VideoPlacement(0.0, 0.0, 10.0, 10.0, 2.0, true).transform(0, 0))
    }

    @Test
    fun aZoomedPictureIsClippedToTheView() {
        // Twice the view's size, shifted up-left by a quarter of it.
        val transform = VideoPlacement(-50.0, -100.0, 200.0, 400.0, 1.0, true).transform(100, 200)!!
        assertEquals(2f, transform.scaleX, 0f)
        assertEquals(2f, transform.scaleY, 0f)
        assertArrayEquals(intArrayOf(25, 50, 75, 150), transform.clip)
        assertNull(VideoPlacement(500.0, 0.0, 50.0, 50.0, 1.0, true).transform(100, 200))
    }

    @Test
    fun pageTimesMapToThisClock() {
        val clock = VideoClock()
        assertNull(clock.toNanos(1000.0))
        clock.set(500.25, 0.4)
        assertEquals(1_500_250_000L, clock.toNanos(1000.0))
        assertNull(clock.toNanos(0.0))
        clock.set(Double.NaN, 1.0)
        assertEquals(500.25, clock.offsetMs!!, 0.0)
        clock.clear()
        assertNull(clock.offsetMs)
    }

    @Test
    fun statsAverageAndStartOver() {
        val stats = VideoStats()
        stats.decoded(8_000_000)
        stats.decoded(12_000_000)
        stats.rendered(100_000_000, 80_000_000, 90_000_000)
        stats.rendered(200_000_000, 210_000_000, null) // before its arrival: left out
        stats.released(95_000_000, 80_000_000)
        stats.bridged(1_000_000, 2_500_000)
        stats.dropped(2)
        val reading = stats.read()
        assertEquals(2, reading.decoded)
        assertEquals(2, reading.rendered)
        assertEquals(1, reading.released)
        assertEquals(2, reading.dropped)
        assertEquals(10.0, reading.decodeMs!!, 1e-9)
        assertEquals(12.0, reading.worstDecodeMs!!, 1e-9)
        assertEquals(20.0, reading.toScreenMs!!, 1e-9)
        assertEquals(10.0, reading.tapToScreenMs!!, 1e-9)
        assertEquals(15.0, reading.toReleaseMs!!, 1e-9)
        assertEquals(1.5, reading.bridgeMs!!, 1e-9)
        assertTrue(reading.describe(0.3).startsWith("stats decoded=2 released=1 rendered=2 dropped=2 decode=10.0/12.0ms"))
        val empty = stats.read()
        assertEquals(0, empty.decoded)
        assertNull(empty.decodeMs)
    }

    @Test
    fun decodersAreRankedLowLatencyHardwareFirst() {
        val order = DecoderChoice.rank(
            listOf(
                DecoderChoice.Candidate("c2.android.hevc.decoder", hardware = false, lowLatency = false, secure = false),
                DecoderChoice.Candidate("c2.qti.hevc.decoder", hardware = true, lowLatency = false, secure = false),
                DecoderChoice.Candidate("c2.qti.hevc.decoder.secure", hardware = true, lowLatency = true, secure = true),
                DecoderChoice.Candidate("c2.qti.hevc.decoder.low_latency", hardware = true, lowLatency = true, secure = false),
            ),
        )
        assertEquals(listOf("c2.qti.hevc.decoder.low_latency", "c2.qti.hevc.decoder", "c2.android.hevc.decoder"), order)
    }

    @Test
    fun theMaximumSizeIsASquareOfTheLongerSide() {
        val anything = { _: Int, _: Int -> true }
        assertEquals(2032 to 2032, DecoderChoice.maxSize(968, 2030, anything))
        assertEquals(1920 to 1920, DecoderChoice.maxSize(1280, 720, anything))
        val small = { w: Int, h: Int -> w <= 1920 && h <= 1088 }
        assertEquals(1280 to 720, DecoderChoice.maxSize(1280, 720, small))
        assertNull(DecoderChoice.maxSize(4000, 4000, small))
        assertNotNull(DecoderChoice.maxSize(0, 0, anything))
        assertEquals(2_000_000, DecoderChoice.inputSize(2000, 2000, 10))
        assertEquals(1 shl 20, DecoderChoice.inputSize(100, 100, 10))
        assertEquals(6_000_000, DecoderChoice.inputSize(100, 100, 3_000_000))
    }
}
