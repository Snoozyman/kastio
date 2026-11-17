// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Surface
import app.kastio.binding.KastioSource
import java.nio.ByteBuffer

/**
 * H.264 encoder fed by a virtual display that mirrors the screen into a fixed
 * landscape frame (portrait content is pillarboxed). No B-frames; keyframes
 * only at start and on request.
 */
class VideoEncoder(val quality: Quality) {
    private val codec = MediaCodec.createEncoderByType(MIME)
    private val capabilities: MediaCodecInfo.CodecCapabilities = codec.codecInfo.getCapabilitiesForType(MIME)
    private val thread = HandlerThread("kastio-video").apply { start() }
    private val supportsHigh = capabilities.profileLevels.any { it.profile == CodecProfileLevel.AVCProfileHigh }

    /** Profiles to advertise, in order of preference. */
    val profiles: List<String> = if (supportsHigh) listOf("high", "baseline") else listOf("baseline")

    private var config: ByteBuffer? = null
    private var renderer: CropRenderer? = null

    @Volatile private var configSent = false

    /** Set before stop(); the callback thread then leaves the codec alone. */
    @Volatile private var stopping = false

    /**
     * Starts encoding at the size and rate the TV accepted in `select`,
     * which never exceed [quality] and [FPS]. With [fill], a landscape screen
     * fills the frame: the screen is captured at its own aspect
     * ([panelWidth] x [panelHeight]) and the centre is kept (see [FillCrop]).
     */
    fun start(
        source: KastioSource,
        projection: MediaProjection,
        densityDpi: Int,
        width: Int,
        height: Int,
        fps: Int,
        fill: Boolean,
        panelWidth: Int,
        panelHeight: Int,
    ): VirtualDisplay {
        val target = prepare(source, width, height, fps, fill, panelWidth, panelHeight)
        return requireNotNull(projection.createVirtualDisplay(
            "kastio",
            target.width,
            target.height,
            densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            target.surface,
            null,
            null,
        )) { "virtual display was not created" }
    }

    /**
     * Takes over an existing virtual display, for a mid-cast `select`: a
     * projection may create only one virtual display (Android 14+), so the
     * display is resized and pointed at this encoder instead.
     */
    fun attach(
        display: VirtualDisplay,
        source: KastioSource,
        densityDpi: Int,
        width: Int,
        height: Int,
        fps: Int,
        fill: Boolean,
        panelWidth: Int,
        panelHeight: Int,
    ) {
        val target = prepare(source, width, height, fps, fill, panelWidth, panelHeight)
        display.resize(target.width, target.height, densityDpi)
        display.surface = target.surface
    }

    /** Where the virtual display draws, and at what size. */
    private class Target(val surface: Surface, val width: Int, val height: Int)

    private fun prepare(
        source: KastioSource,
        width: Int,
        height: Int,
        fps: Int,
        fill: Boolean,
        panelWidth: Int,
        panelHeight: Int,
    ): Target {
        val format = MediaFormat.createVideoFormat(MIME, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, START_BITRATE)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            // KEY_FRAME_RATE is only a hint; the display can deliver 60 or
            // 120 frames per second. Cap what reaches the encoder to the fps
            // the TV was promised in select.
            setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, fps.toFloat())
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, KEYFRAME_INTERVAL_S)
            setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            // No KEY_PREPEND_HEADER_TO_SYNC_FRAMES: encoders that lack it fail
            // configure() (the emulator's c2.android.avc does), and send()
            // already puts the parameter sets in front of every keyframe.
            // Keep frames coming on a still screen so the TV's buffer moves.
            setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
            if (supportsHigh) {
                setInteger(MediaFormat.KEY_PROFILE, CodecProfileLevel.AVCProfileHigh)
                setInteger(MediaFormat.KEY_LEVEL, CodecProfileLevel.AVCLevel41)
            }
            if (capabilities.encoderCapabilities?.isBitrateModeSupported(
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR,
                ) == true
            ) {
                setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                capabilities.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
            ) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }
        codec.setCallback(Callback(source), Handler(thread.looper))
        codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = codec.createInputSurface()
        codec.start()
        val plan = FillCrop.plan(panelWidth, panelHeight, width, height)
        val renderer = if (fill && plan != FillCrop.Plan(width, height, 0, 0)) {
            try {
                CropRenderer(surface, width, height, plan)
            } catch (e: CropRenderer.GlException) {
                Log.w(TAG, "fill unavailable, sending the whole screen", e)
                null
            }
        } else {
            null
        }
        this.renderer = renderer
        return Target(
            renderer?.input ?: surface,
            renderer?.let { plan.captureWidth } ?: width,
            renderer?.let { plan.captureHeight } ?: height,
        )
    }

    fun requestKeyframe() = setParameter(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)

    fun setBitrate(bitsPerSecond: Int) = setParameter(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitsPerSecond)

    private fun setParameter(key: String, value: Int) {
        try {
            codec.setParameters(Bundle().apply { putInt(key, value) })
        } catch (e: IllegalStateException) {
            Log.w(TAG, "encoder rejected $key", e)
        }
    }

    fun stop() {
        stopping = true
        renderer?.release()
        renderer = null
        try {
            codec.stop()
        } catch (_: IllegalStateException) {
        }
        codec.release()
        thread.quitSafely()
    }

    private inner class Callback(private val source: KastioSource) : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) = Unit

        override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            if (stopping) return
            // stop() runs on another thread and can win the race after the
            // check above; a buffer that loses it is simply dropped.
            try {
                val buffer = codec.getOutputBuffer(index)
                if (buffer != null && info.size > 0) send(source, buffer, info)
                codec.releaseOutputBuffer(index, false)
            } catch (e: IllegalStateException) {
                Log.i(TAG, "encoder stopped while a buffer was out: ${e.message}")
            }
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            Log.e(TAG, "video encoder error", e)
        }

        override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) = Unit
    }

    private fun send(source: KastioSource, buffer: ByteBuffer, info: MediaCodec.BufferInfo) {
        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
            config = Frames.copyDirect(buffer, info.offset, info.size)
            configSent = false
            return
        }
        val cfg = config ?: return
        if (!configSent) {
            // The session refuses media until it streams; CONFIG goes first.
            configSent = source.sendFrame(
                KastioSource.TYPE_VIDEO, KastioSource.FLAG_CONFIG, KastioSource.TRACK_VIDEO,
                info.presentationTimeUs, cfg, 0, cfg.capacity(),
            )
            if (!configSent) return
        }
        val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
        if (key && !Frames.startsWithSps(buffer, info.offset, info.size)) {
            // The spec wants parameter sets in-band in every KEY frame.
            val joined = Frames.concatDirect(cfg, buffer, info.offset, info.size)
            source.sendFrame(
                KastioSource.TYPE_VIDEO, KastioSource.FLAG_KEY, KastioSource.TRACK_VIDEO,
                info.presentationTimeUs, joined, 0, joined.capacity(),
            )
            return
        }
        source.sendFrame(
            KastioSource.TYPE_VIDEO, if (key) KastioSource.FLAG_KEY else 0, KastioSource.TRACK_VIDEO,
            info.presentationTimeUs, buffer, info.offset, info.size,
        )
    }

    companion object {
        private const val TAG = "Kastio"
        private const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
        const val FPS = 30
        private const val START_BITRATE = 6_000_000
        private const val KEYFRAME_INTERVAL_S = 3600

        /** True if the device has a hardware or software H.264 encoder. */
        fun available(): Boolean =
            MediaCodecList(MediaCodecList.REGULAR_CODECS).findEncoderForFormat(
                MediaFormat.createVideoFormat(MIME, 1280, 720),
            ) != null
    }
}
