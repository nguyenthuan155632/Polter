package dev.polter.viewer

import java.io.ByteArrayOutputStream

/**
 * Just enough of H.264 / H.265 Annex B streams to find the parameter sets of a key frame,
 * which some decoders want as codec-specific data when they are configured.
 */
object AnnexB {
    private val START_CODE = byteArrayOf(0, 0, 0, 1)

    /** One NAL unit: its type and where its bytes (after the start code) are in the frame. */
    class Nal(val type: Int, val start: Int, val end: Int)

    /** The NAL units of `data` from `offset` on. */
    fun units(data: ByteArray, offset: Int, hevc: Boolean): List<Nal> {
        val starts = ArrayList<Int>()
        val codeStarts = ArrayList<Int>()
        var i = offset
        while (i + 2 < data.size) {
            if (data[i].toInt() == 0 && data[i + 1].toInt() == 0 && data[i + 2].toInt() == 1) {
                codeStarts += if (i > offset && data[i - 1].toInt() == 0) i - 1 else i
                starts += i + 3
                i += 3
            } else {
                i += 1
            }
        }
        return starts.mapIndexedNotNull { index, start ->
            val end = if (index + 1 < starts.size) codeStarts[index + 1] else data.size
            if (start >= end) return@mapIndexedNotNull null
            val header = data[start].toInt() and 0xff
            val type = if (hevc) (header shr 1) and 0x3f else header and 0x1f
            Nal(type, start, end)
        }
    }

    private fun isParameterSet(type: Int, hevc: Boolean) =
        if (hevc) type in 32..34 else type == 7 || type == 8

    /**
     * Codec-specific data for MediaFormat: H.264 gives [SPS, PPS] (csd-0, csd-1), H.265 one
     * buffer with VPS, SPS and PPS (csd-0); each unit with a start code. Empty when the frame
     * carries none.
     */
    fun codecData(data: ByteArray, offset: Int, hevc: Boolean): List<ByteArray> {
        val sets = units(data, offset, hevc).filter { isParameterSet(it.type, hevc) }
        if (sets.isEmpty()) return emptyList()
        fun joined(units: List<Nal>): ByteArray {
            val out = ByteArrayOutputStream()
            for (nal in units) {
                out.write(START_CODE)
                out.write(data, nal.start, nal.end - nal.start)
            }
            return out.toByteArray()
        }
        if (hevc) return listOf(joined(sets))
        val sps = sets.filter { it.type == 7 }
        val pps = sets.filter { it.type == 8 }
        if (sps.isEmpty() || pps.isEmpty()) return emptyList()
        return listOf(joined(sps), joined(pps))
    }
}
