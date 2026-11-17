// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import kotlin.math.roundToInt

/**
 * Geometry for "fill the TV": capture the screen at its own landscape aspect,
 * then keep the centre region with the output's aspect. A 20:9 phone loses
 * its left and right edges, where a full-screen 16:9 video has black bars; a
 * device narrower than the output loses its top and bottom instead.
 */
object FillCrop {
    /** Size of the mirrored capture and the part of it that is kept, in capture pixels. */
    data class Plan(val captureWidth: Int, val captureHeight: Int, val left: Int, val top: Int) {
        fun right(outWidth: Int) = left + outWidth
        fun bottom(outHeight: Int) = top + outHeight
    }

    /**
     * For a panel of [panelWidth] x [panelHeight] in any orientation and an
     * output of [outWidth] x [outHeight] (landscape), the capture size and
     * crop offset. The kept region is exactly the output size, so pixels are
     * copied 1:1 without scaling.
     */
    fun plan(panelWidth: Int, panelHeight: Int, outWidth: Int, outHeight: Int): Plan {
        val long = maxOf(panelWidth, panelHeight).toDouble()
        val short = minOf(panelWidth, panelHeight).toDouble()
        val panelAspect = long / short
        val outAspect = outWidth.toDouble() / outHeight
        return if (panelAspect >= outAspect) {
            val captureWidth = even(outHeight * panelAspect)
            Plan(captureWidth, outHeight, (captureWidth - outWidth) / 2, 0)
        } else {
            val captureHeight = even(outWidth / panelAspect)
            Plan(outWidth, captureHeight, 0, (captureHeight - outHeight) / 2)
        }
    }

    /** Video buffers want even sizes. */
    private fun even(value: Double): Int = (value / 2).roundToInt() * 2
}
