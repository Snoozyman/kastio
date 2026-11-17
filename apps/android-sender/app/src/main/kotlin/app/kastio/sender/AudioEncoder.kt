// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.util.Log
import app.kastio.binding.KastioSource
import java.nio.ByteBuffer

/**
 * Captures what other apps play (apps that block capture stay silent) and
 * encodes it as AAC-LC, 48 kHz stereo, 128 kbit/s. Timestamps are on the
 * monotonic clock, like the video's.
 */
@SuppressLint("MissingPermission") // CastService checks RECORD_AUDIO first.
class AudioEncoder(private val source: KastioSource, projection: MediaProjection) {
    private val record: AudioRecord
    private val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
    private val thread = Thread(::run, "kastio-audio")

    @Volatile private var running = false
    private var config: ByteBuffer? = null
    private var configSent = false

    init {
        val capture = AudioPlaybackCaptureConfiguration.Builder(projection)
            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
            .addMatchingUsage(AudioAttributes.USAGE_GAME)
            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
            .build()
        val format = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(SAMPLE_RATE)
            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
            .build()
        val minBuffer = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT)
        record = AudioRecord.Builder()
            .setAudioFormat(format)
            .setBufferSizeInBytes(maxOf(minBuffer, CHUNK_BYTES * 4))
            .setAudioPlaybackCaptureConfig(capture)
            .build()
        val aac = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, SAMPLE_RATE, CHANNELS).apply {
            setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE)
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, CHUNK_BYTES)
        }
        codec.configure(aac, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
    }

    fun start() {
        running = true
        codec.start()
        record.startRecording()
        thread.start()
    }

    fun stop() {
        running = false
        thread.join(500)
        try {
            record.stop()
        } catch (_: IllegalStateException) {
        }
        record.release()
        try {
            codec.stop()
        } catch (_: IllegalStateException) {
        }
        codec.release()
    }

    private fun run() {
        val pcm = ByteArray(CHUNK_BYTES)
        val info = MediaCodec.BufferInfo()
        val stamp = AudioTimestamp()
        var frames = 0L
        var peak = 0
        var levelFrames = 0L
        while (running) {
            val read = record.read(pcm, 0, pcm.size)
            if (read <= 0) continue
            if (BuildConfig.DEBUG) {
                // Shows whether capture still hears the apps, e.g. while the phone is muted.
                peak = maxOf(peak, peakOf(pcm, read))
                levelFrames += read / BYTES_PER_FRAME
                if (levelFrames >= SAMPLE_RATE * 2L) {
                    Log.i(TAG, "audio peak $peak of 32767")
                    peak = 0
                    levelFrames = 0
                }
            }
            val pts = ptsOf(frames, stamp)
            frames += read / BYTES_PER_FRAME
            val input = codec.dequeueInputBuffer(10_000)
            if (input >= 0) {
                codec.getInputBuffer(input)?.apply {
                    clear()
                    put(pcm, 0, read)
                }
                codec.queueInputBuffer(input, 0, read, pts, 0)
            }
            drain(info)
        }
    }

    /** Monotonic time of PCM frame [frame], from AudioRecord's timestamp. */
    private fun ptsOf(frame: Long, stamp: AudioTimestamp): Long {
        val ok = record.getTimestamp(stamp, AudioTimestamp.TIMEBASE_MONOTONIC) == AudioRecord.SUCCESS
        return if (ok) {
            stamp.nanoTime / 1000 + (frame - stamp.framePosition) * 1_000_000 / SAMPLE_RATE
        } else {
            System.nanoTime() / 1000
        }
    }

    private fun drain(info: MediaCodec.BufferInfo) {
        while (true) {
            val index = codec.dequeueOutputBuffer(info, 0)
            if (index < 0) return
            val buffer = codec.getOutputBuffer(index)
            if (buffer != null && info.size > 0) send(buffer, info)
            codec.releaseOutputBuffer(index, false)
        }
    }

    private fun send(buffer: ByteBuffer, info: MediaCodec.BufferInfo) {
        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
            config = Frames.copyDirect(buffer, info.offset, info.size)
            configSent = false
            return
        }
        val cfg = config ?: return
        if (!configSent) {
            configSent = source.sendFrame(
                KastioSource.TYPE_AUDIO, KastioSource.FLAG_CONFIG, KastioSource.TRACK_AUDIO,
                info.presentationTimeUs, cfg, 0, cfg.capacity(),
            )
            if (!configSent) return
        }
        val sent = source.sendFrame(
            KastioSource.TYPE_AUDIO, KastioSource.FLAG_KEY, KastioSource.TRACK_AUDIO,
            info.presentationTimeUs, buffer, info.offset, info.size,
        )
        if (!sent) Log.v("Kastio", "audio frame refused")
    }

    companion object {
        const val SAMPLE_RATE = 48_000
        const val CHANNELS = 2
        private const val BITRATE = 128_000
        private const val BYTES_PER_FRAME = 4
        /** One AAC frame's worth of PCM: 1024 stereo 16-bit frames. */
        private const val CHUNK_BYTES = 1024 * BYTES_PER_FRAME
        private const val TAG = "Kastio"

        /** The loudest sample in [length] bytes of 16-bit little-endian PCM, 0 to 32767. */
        fun peakOf(pcm: ByteArray, length: Int): Int {
            var peak = 0
            var i = 0
            while (i + 1 < length) {
                val sample = (pcm[i].toInt() and 0xff) or (pcm[i + 1].toInt() shl 8)
                peak = maxOf(peak, minOf(32767, kotlin.math.abs(sample)))
                i += 2
            }
            return peak
        }
    }
}
