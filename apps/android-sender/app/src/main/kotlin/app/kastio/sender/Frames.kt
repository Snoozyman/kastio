// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.nio.ByteBuffer

/** Small helpers for encoded buffers. */
object Frames {
    /** Copies [size] bytes from [offset] into a new direct buffer. */
    fun copyDirect(src: ByteBuffer, offset: Int, size: Int): ByteBuffer {
        val out = ByteBuffer.allocateDirect(size)
        val view = src.duplicate()
        view.limit(offset + size).position(offset)
        out.put(view)
        out.flip()
        return out
    }

    /** [first] followed by [size] bytes of [src] from [offset], in a direct buffer. */
    fun concatDirect(first: ByteBuffer, src: ByteBuffer, offset: Int, size: Int): ByteBuffer {
        val out = ByteBuffer.allocateDirect(first.capacity() + size)
        val head = first.duplicate()
        head.clear()
        out.put(head)
        val view = src.duplicate()
        view.limit(offset + size).position(offset)
        out.put(view)
        out.flip()
        return out
    }

    /** True if the first NAL unit of an Annex B access unit is an SPS. */
    fun startsWithSps(buf: ByteBuffer, offset: Int, size: Int): Boolean {
        var i = offset
        val end = offset + size
        while (i + 3 < end) {
            if (buf.get(i).toInt() == 0 && buf.get(i + 1).toInt() == 0 && buf.get(i + 2).toInt() == 1) {
                return (buf.get(i + 3).toInt() and 0x1f) == 7
            }
            i++
        }
        return false
    }
}
