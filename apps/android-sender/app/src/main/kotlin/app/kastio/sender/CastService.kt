// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.display.VirtualDisplay
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.media.AudioManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.net.ConnectivityManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import android.view.Display
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import app.kastio.binding.KastioSource
import app.kastio.binding.Pairing
import java.net.Inet4Address
import org.json.JSONObject
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

enum class CastState { IDLE, WAITING, STREAMING }

/**
 * Foreground service that owns one cast: screen capture, encoders and the
 * Kastio source the TV dials into.
 */
class CastService : Service(), KastioSource.Listener {
    private val main = Handler(Looper.getMainLooper())
    private val scope = MainScope()
    private var launched: Launcher.Launched? = null
    private var limitScheduled = false
    private var mutedPhone = false
    private var source: KastioSource? = null
    private var projection: MediaProjection? = null
    private var display: VirtualDisplay? = null
    private var video: VideoEncoder? = null
    private var withAudio = false
    /** The video size this phone advertised; a desktop sink follows rotation. */
    private var advertised: Pair<Int, Int>? = null
    private var audio: AudioEncoder? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> begin(intent)
            ACTION_STOP -> finishCast()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        finishCast()
        scope.cancel()
        super.onDestroy()
    }

    private fun begin(intent: Intent) {
        if (source != null) return
        // Android 14 requires the foreground service before the projection.
        startForeground(NOTIFICATION_ID, notification(streaming = false), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
        val data: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(EXTRA_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(EXTRA_DATA)
        }
        val code = intent.getIntExtra(EXTRA_RESULT_CODE, 0)
        try {
            val settings = runBlocking { loadSettings() }
            val advertise = runBlocking { DebugOverrides.advertise(this@CastService) }
            val manager = getSystemService(MediaProjectionManager::class.java)
            val projection = requireNotNull(manager.getMediaProjection(code, requireNotNull(data) { "no consent data" })) {
                "capture consent was not usable"
            }
            this.projection = projection
            projection.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() = main.post(::finishCast).let { }
            }, main)

            val video = VideoEncoder(settings.quality)
            this.video = video
            val withAudio = settings.audio && ContextCompat.checkSelfPermission(
                this, Manifest.permission.RECORD_AUDIO,
            ) == PackageManager.PERMISSION_GRANTED
            this.withAudio = withAudio

            val token = Pairing.newToken()
            val sessionId = Pairing.newSessionId()
            val source = KastioSource.listen(
                KastioSource.Config(
                    deviceName = Build.MODEL.take(64),
                    capabilitiesJson = capabilities(video, withAudio, frameSize(video.quality).also { advertised = it }),
                    token = token,
                    sessionId = sessionId,
                    port = advertise.port,
                ),
                this,
            )
            this.source = source

            val port = source.stats().boundPort
            val uri = Pairing.connectUri(advertise.host ?: wifiAddress() ?: "127.0.0.1", port, sessionId)
            val launchParams = Pairing.launchParams(uri, token)
            if (BuildConfig.DEBUG) {
                // Debug builds only: `kastio-test-sink --adb` reads this.
                Log.i(TAG, "kastio-launch-params $launchParams")
            }
            scope.launch { launchReceiver(launchParams) }

            if (BuildConfig.DEBUG) logStats()
            // The video encoder starts once select says what the TV accepted.
            if (withAudio) {
                audio = AudioEncoder(source, projection).also { it.start() }
                if (!settings.phoneSound) mutePhone()
            }
            state.value = CastState.WAITING
            CastWidget.refresh(this)
        } catch (e: Exception) {
            Log.e(TAG, "cast failed to start", e)
            Toast.makeText(this, getString(R.string.cast_failed, e.message), Toast.LENGTH_LONG).show()
            finishCast()
        }
    }

    /**
     * Finds the saved device at its current address and starts its receiver,
     * which then dials this phone. Without a saved device the receiver is
     * started by hand, as in development.
     */
    private suspend fun launchReceiver(launchParams: String) {
        val saved = Devices.load(this) ?: return
        try {
            val found = Discovery.find(this, saved.id)
                ?: DebugOverrides.fallback(saved)
                ?: throw Launcher.LaunchException(getString(R.string.device_not_found, saved.name))
            val device = found.copy(name = saved.name, ssapKey = saved.ssapKey)
            if (device != saved) {
                // Keep the user's name and the TV's key; refresh where it lives.
                Devices.save(this, device)
            }
            launched = Launcher.launch(this, device, launchParams) {
                main.post {
                    Toast.makeText(this, getString(R.string.tv_prompt, device.name), Toast.LENGTH_LONG).show()
                }
            }
        } catch (e: java.io.IOException) {
            Log.w(TAG, "launch failed", e)
            Toast.makeText(this, getString(R.string.cast_failed, e.message), Toast.LENGTH_LONG).show()
            finishCast()
        }
    }

    /**
     * Silences the phone's media output while the TV plays the sound. The
     * mute flag keeps the user's volume level, and a volume key undoes it if
     * the app dies mid-cast. Playback capture still receives the audio.
     */
    private fun mutePhone() {
        val am = getSystemService(AudioManager::class.java)
        if (am.isStreamMute(AudioManager.STREAM_MUSIC)) return
        am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_MUTE, 0)
        mutedPhone = true
    }

    private fun unmutePhone() {
        if (!mutedPhone) return
        mutedPhone = false
        val am = getSystemService(AudioManager::class.java)
        if (am.isStreamMute(AudioManager.STREAM_MUSIC)) {
            am.adjustStreamVolume(AudioManager.STREAM_MUSIC, AudioManager.ADJUST_UNMUTE, 0)
        }
    }

    /** Debug builds: congestion figures every 2 s, for tuning on real networks. */
    private fun logStats() {
        val s = source ?: return
        val st = s.stats()
        Log.i(TAG, "stats bitrate=${st.bitrate} queueMs=${st.sendQueueMs} rttMs=${st.rttMs} sent=${st.framesSent} dropped=${st.framesDropped} sinkLatencyMs=${st.latencyMs}")
        main.postDelayed(::logStats, 2000)
    }

    /**
     * TVs get the fixed landscape frame; a desktop sink gets the screen's own
     * shape at the start of the cast (spec, MVP profile), so its window shows
     * no bars. `select` then picks this size.
     */
    private fun frameSize(quality: Quality): Pair<Int, Int> {
        val kind = runBlocking { Devices.load(this@CastService) }?.kind
        if (kind != DeviceKind.KASTIO_SINK) return quality.width to quality.height
        val mode = getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY).mode
        val landscape = resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
        return FillCrop.desktopFrame(mode.physicalWidth, mode.physicalHeight, landscape, quality.width, quality.height)
    }

    private fun capabilities(video: VideoEncoder, withAudio: Boolean, size: Pair<Int, Int>): String {
        val (width, height) = size
        val videoCaps = video.profiles.joinToString(",") { profile ->
            "{\"codec\":\"h264\",\"profile\":\"$profile\",\"maxWidth\":$width,\"maxHeight\":$height,\"maxFps\":${VideoEncoder.FPS}}"
        }
        val audioCaps = if (withAudio) {
            "{\"codec\":\"aac-lc\",\"rates\":[${AudioEncoder.SAMPLE_RATE}],\"channels\":${AudioEncoder.CHANNELS}}"
        } else {
            ""
        }
        return "{\"video\":[$videoCaps],\"audio\":[$audioCaps]}"
    }

    private fun wifiAddress(): String? {
        val cm = getSystemService(ConnectivityManager::class.java)
        val links = cm.getLinkProperties(cm.activeNetwork) ?: return null
        return links.linkAddresses.map { it.address }
            .firstOrNull { it is Inet4Address && !it.isLoopbackAddress }
            ?.hostAddress
    }

    private fun finishCast() {
        main.removeCallbacksAndMessages(null)
        scope.coroutineContext.cancelChildren()
        launched?.let { done ->
            val previous = done.previousApp
            if (Ssap.isRestorable(previous) && previous != null) {
                val context = applicationContext
                afterCast.launch { Launcher.restore(context, done.device, previous) }
            }
        }
        launched = null
        limitScheduled = false
        source?.stop()
        audio?.stop()
        audio = null
        unmutePhone()
        display?.release()
        display = null
        video?.stop()
        video = null
        projection?.stop()
        projection = null
        // Waits for the session thread; no listener call comes after this.
        source?.close()
        source = null
        state.value = CastState.IDLE
        CastWidget.refresh(this)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /** Free casts end after [SessionLimit.FREE_SESSION]; the unlock is re-checked at each step. */
    private fun scheduleLimit() {
        if (limitScheduled) return
        limitScheduled = true
        val store = Store.get(this)
        val limit = runBlocking { DebugOverrides.freeSession(this@CastService) }
        for ((delay, step) in SessionLimit.schedule(store.unlocked.value, limit)) {
            main.postDelayed({
                if (store.unlocked.value || source == null) return@postDelayed
                when (step) {
                    SessionLimit.Step.WARN -> getSystemService(NotificationManager::class.java)
                        .notify(NOTIFICATION_ID, notification(streaming = true, lastMinute = true))
                    SessionLimit.Step.END -> {
                        Log.i(TAG, "free session limit reached")
                        notifyLimitReached()
                        finishCast()
                    }
                }
            }, delay.inWholeMilliseconds)
        }
    }

    private fun notifyLimitReached() {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_UNLOCK, getString(R.string.notification_channel_unlock), NotificationManager.IMPORTANCE_DEFAULT),
        )
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, SettingsActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val minutes = SessionLimit.FREE_SESSION.inWholeMinutes.toInt()
        nm.notify(
            LIMIT_NOTIFICATION_ID,
            NotificationCompat.Builder(this, CHANNEL_UNLOCK)
                .setSmallIcon(R.drawable.ic_tile)
                .setContentTitle(getString(R.string.limit_title))
                .setContentText(resources.getQuantityString(R.plurals.limit_text, minutes, minutes))
                .setContentIntent(open)
                .setAutoCancel(true)
                .build(),
        )
    }

    // KastioSource.Listener, called on the session thread.

    override fun onState(state: Int) {
        when (state) {
            KastioSource.STATE_STREAMING -> main.post {
                Companion.state.value = CastState.STREAMING
                CastWidget.refresh(this)
                getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, notification(streaming = true))
                scheduleLimit()
            }
            KastioSource.STATE_CLOSED -> main.post(::finishCast)
        }
    }

    override fun onKeyframeRequest(track: Int) {
        if (track == KastioSource.TRACK_VIDEO) video?.requestKeyframe()
    }

    override fun onBitrate(track: Int, bitsPerSecond: Int) {
        if (track == KastioSource.TRACK_VIDEO) video?.setBitrate(bitsPerSecond)
    }

    override fun onSelect(selectJson: String) {
        main.post { startVideo(selectJson) }
    }

    /**
     * "Fill the TV screen" crops for a 16:9 TV. A desktop window can be any
     * shape, so Kastio sinks always get the whole screen.
     */
    private fun fillsScreen(): Boolean {
        val kind = launched?.device?.kind ?: runBlocking { Devices.load(this@CastService) }?.kind
        return kind == DeviceKind.LG_TV && runBlocking { loadSettings() }.fillTv
    }

    private fun startVideo(selectJson: String) {
        val old = video ?: return
        val source = source ?: return
        val projection = projection ?: return
        try {
            val tracks = JSONObject(selectJson).getJSONArray("tracks")
            val track = (0 until tracks.length()).map(tracks::getJSONObject).first { it.getString("kind") == "video" }
            val panel = getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY).mode
            val existing = display
            if (existing == null) {
                display = old.start(
                    source,
                    projection,
                    resources.displayMetrics.densityDpi,
                    track.getInt("width"),
                    track.getInt("height"),
                    track.getInt("fps"),
                    fill = fillsScreen(),
                    panelWidth = panel.physicalWidth,
                    panelHeight = panel.physicalHeight,
                )
            } else {
                // A mid-cast select (rotation): a fresh encoder at the new size
                // takes over the display, which sends CONFIG then KEY.
                val next = VideoEncoder(old.quality)
                next.attach(
                    existing,
                    source,
                    resources.displayMetrics.densityDpi,
                    track.getInt("width"),
                    track.getInt("height"),
                    track.getInt("fps"),
                    fill = fillsScreen(),
                    panelWidth = panel.physicalWidth,
                    panelHeight = panel.physicalHeight,
                )
                video = next
                old.stop()
            }
        } catch (e: Exception) {
            Log.e(TAG, "cannot start video for select $selectJson", e)
            finishCast()
        }
    }

    /** Rotation while casting to a desktop sink: renegotiate the new shape. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val source = source ?: return
        val video = video ?: return
        if (state.value != CastState.STREAMING) return
        val size = frameSize(video.quality)
        if (size == advertised) return
        if (source.reselect(capabilities(video, withAudio, size))) {
            advertised = size
            Log.i(TAG, "renegotiating for ${size.first}x${size.second}")
        }
    }

    override fun onError(code: Int, message: String) {
        Log.w(TAG, "session error $code: $message")
    }

    private fun notification(streaming: Boolean, lastMinute: Boolean = false): Notification {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.notification_channel), NotificationManager.IMPORTANCE_LOW),
        )
        val stop = PendingIntent.getService(
            this, 0, Intent(this, CastService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_tile)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(
                getString(
                    when {
                        lastMinute -> R.string.notification_last_minute
                        streaming -> R.string.notification_streaming
                        else -> R.string.notification_waiting
                    },
                ),
            )
            .setOngoing(true)
            .addAction(0, getString(R.string.notification_stop), stop)
            .build()
    }

    companion object {
        private const val TAG = "Kastio"
        private const val CHANNEL = "cast"
        private const val NOTIFICATION_ID = 1
        private const val LIMIT_NOTIFICATION_ID = 2
        private const val CHANNEL_UNLOCK = "unlock"
        const val ACTION_START = "app.kastio.sender.START"
        const val ACTION_STOP = "app.kastio.sender.STOP"
        private const val EXTRA_RESULT_CODE = "result_code"
        private const val EXTRA_DATA = "data"

        /** Outlives the service, so the TV can be switched back after the cast stops. */
        private val afterCast = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        /** What the tile shows. Written only on the main thread. */
        val state = MutableStateFlow(CastState.IDLE)

        fun start(context: Context, resultCode: Int, data: Intent) {
            val intent = Intent(context, CastService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_RESULT_CODE, resultCode)
                .putExtra(EXTRA_DATA, data)
            context.startForegroundService(intent)
        }
    }
}
