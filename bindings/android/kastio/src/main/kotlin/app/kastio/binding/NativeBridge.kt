// SPDX-License-Identifier: MIT OR Apache-2.0
package app.kastio.binding

import java.nio.ByteBuffer

/** Native methods in libkastio.so (bindings/android/jni). Use [KastioSource]. */
internal object NativeBridge {
    init {
        System.loadLibrary("kastio")
    }

    @JvmStatic
    external fun sourceListen(
        deviceName: String,
        capabilitiesJson: String,
        token: ByteArray,
        sessionId: String,
        port: Int,
        startBitrate: Int,
        minBitrate: Int,
        maxBitrate: Int,
        listener: KastioSource.Listener,
    ): Long

    @JvmStatic
    external fun sendFrame(
        handle: Long,
        type: Int,
        flags: Int,
        track: Int,
        ptsUs: Long,
        buffer: ByteBuffer,
        offset: Int,
        size: Int,
    ): Int

    @JvmStatic
    external fun stats(handle: Long, out: LongArray)

    @JvmStatic
    external fun reselect(handle: Long, capabilitiesJson: String): Int

    external fun close(handle: Long)

    @JvmStatic
    external fun free(handle: Long)
}
