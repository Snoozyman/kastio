// SPDX-License-Identifier: MIT OR Apache-2.0
package app.kastio.binding

import java.nio.ByteBuffer
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write

/**
 * A listening Kastio source: the TV dials in, and the app feeds encoded frames.
 *
 * Methods may be called from any thread. [Listener] calls arrive on one
 * library-owned thread and never after [close] returns.
 */
class KastioSource private constructor(private var handle: Long) : AutoCloseable {
    /** Callbacks from the session thread. */
    interface Listener {
        /** New state, one of the `STATE_*` constants. */
        fun onState(state: Int)

        /** Encode a keyframe on [track] as soon as possible. */
        fun onKeyframeRequest(track: Int)

        /** Set the encoder for [track] to [bitsPerSecond]. */
        fun onBitrate(track: Int, bitsPerSecond: Int)

        /**
         * The `select` sent to the TV, as JSON. Configure the encoders to
         * its tracks' resolution and frame rate before sending frames.
         */
        fun onSelect(selectJson: String)

        /** A spec error code (1000 and up) or a `LOCAL_*` code. */
        fun onError(code: Int, message: String)
    }

    /** Everything a session needs; see kastio.h `kastio_config`. */
    class Config(
        val deviceName: String,
        /** JSON object with the `video` and `audio` arrays of `hello`. */
        val capabilitiesJson: String,
        /** 32 random bytes from [Pairing.newToken]. */
        val token: ByteArray,
        /** From [Pairing.newSessionId]. */
        val sessionId: String,
        /** 0 picks a free port. */
        val port: Int = 0,
        val startBitrate: Int = 0,
        val minBitrate: Int = 0,
        val maxBitrate: Int = 0,
    )

    /** Counters; see kastio.h `kastio_stats`. */
    data class Stats(
        val bitrate: Long,
        val sendQueueMs: Long,
        val latencyMs: Long,
        val rttMs: Long,
        val framesSent: Long,
        val framesDropped: Long,
        val framesReceived: Long,
        val boundPort: Int,
    )

    private val lock = ReentrantReadWriteLock()

    /**
     * Queues one encoded frame. [buffer] must be a direct buffer, such as a
     * MediaCodec output buffer; [size] bytes from [offset] are copied once.
     * Returns false if the session refused it (for example, not streaming yet).
     */
    fun sendFrame(type: Int, flags: Int, track: Int, ptsUs: Long, buffer: ByteBuffer, offset: Int, size: Int): Boolean =
        lock.read {
            handle != 0L && NativeBridge.sendFrame(handle, type, flags, track, ptsUs, buffer, offset, size) == STATUS_OK
        }

    /** Current counters, or all zero once closed. */
    fun stats(): Stats = lock.read {
        val v = LongArray(8)
        if (handle != 0L) NativeBridge.stats(handle, v)
        Stats(v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7].toInt())
    }

    /**
     * Renegotiates mid-cast with new capabilities (same JSON as at listen),
     * for example a new screen shape after rotation. On success the listener
     * gets [Listener.onSelect] with the new `select`: set the encoder up for
     * it and send CONFIG then a KEY frame. Returns false if refused.
     */
    fun reselect(capabilitiesJson: String): Boolean = lock.read {
        handle != 0L && NativeBridge.reselect(handle, capabilitiesJson) == STATUS_OK
    }

    /** Ends the session with `bye`; the listener still reports the close. */
    fun stop() = lock.read {
        if (handle != 0L) NativeBridge.close(handle)
    }

    /** Frees the session. No listener call happens after this returns. */
    override fun close() = lock.write {
        if (handle != 0L) {
            NativeBridge.free(handle)
            handle = 0L
        }
    }

    companion object {
        const val TYPE_VIDEO = 1
        const val TYPE_AUDIO = 2
        const val FLAG_KEY = 1
        const val FLAG_CONFIG = 2

        /** Track ids the core assigns in `select`. */
        const val TRACK_VIDEO = 1
        const val TRACK_AUDIO = 2

        const val STATE_CONNECTED = 0
        const val STATE_AUTHENTICATING = 1
        const val STATE_NEGOTIATING = 2
        const val STATE_STREAMING = 3
        const val STATE_CLOSED = 4

        const val LOCAL_SILENCE = -1
        const val LOCAL_CARRIER_CLOSED = -2

        private const val STATUS_OK = 0

        /**
         * Starts listening and returns at once; the bound port is in
         * [stats]. Throws [IllegalStateException] if the port cannot be bound
         * or the config is malformed.
         */
        fun listen(config: Config, listener: Listener): KastioSource {
            val handle = NativeBridge.sourceListen(
                config.deviceName,
                config.capabilitiesJson,
                config.token,
                config.sessionId,
                config.port,
                config.startBitrate,
                config.minBitrate,
                config.maxBitrate,
                listener,
            )
            check(handle != 0L) { "kastio source did not start" }
            return KastioSource(handle)
        }
    }
}
