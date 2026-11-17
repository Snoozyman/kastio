// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Test

class AudioPeakTest {
    private fun pcm(vararg samples: Int) = ByteArray(samples.size * 2).also { out ->
        samples.forEachIndexed { i, s ->
            out[2 * i] = (s and 0xff).toByte()
            out[2 * i + 1] = (s shr 8).toByte()
        }
    }

    @Test
    fun silenceIsZero() {
        assertEquals(0, AudioEncoder.peakOf(pcm(0, 0, 0, 0), 8))
    }

    @Test
    fun negativeSamplesCount() {
        assertEquals(1200, AudioEncoder.peakOf(pcm(100, -1200, 300), 6))
    }

    @Test
    fun fullScaleNegativeClampsTo32767() {
        assertEquals(32767, AudioEncoder.peakOf(pcm(-32768), 2))
    }

    @Test
    fun onlyReadsLength() {
        assertEquals(5, AudioEncoder.peakOf(pcm(5, 30000), 2))
    }
}
