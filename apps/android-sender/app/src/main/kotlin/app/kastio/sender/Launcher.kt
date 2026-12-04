// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import android.util.Log
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject

/** Starts the receiver on a discovered device and hands it the launch parameters. */
object Launcher {
    private const val TAG = "Kastio"

    class LaunchException(message: String) : IOException(message)

    /** What to undo when the cast ends: the TV app that was in front before. */
    data class Launched(val device: Device, val previousApp: String?)

    /**
     * Launches the receiver. [onPrompt] runs (on an I/O thread) when an LG TV
     * is asking the user to allow this phone.
     */
    suspend fun launch(context: Context, device: Device, launchParams: String, onPrompt: () -> Unit): Launched =
        withContext(Dispatchers.IO) {
            when (device.kind) {
                DeviceKind.KASTIO_SINK -> {
                    postLaunch(context, device, launchParams)
                    Launched(device, previousApp = null)
                }
                DeviceKind.LG_TV -> launchOnTv(context, device, launchParams, onPrompt)
            }
        }

    /** Switches an LG TV back to [appId], such as the HDMI input it showed before. Best effort. */
    suspend fun restore(context: Context, device: Device, appId: String) = withContext(Dispatchers.IO) {
        val key = device.ssapKey ?: return@withContext
        try {
            SsapClient.connect(Discovery.networkFor(context, device.host), device.host).use { tv ->
                tv.register(key) { /* a known key does not prompt */ }
                tv.launch(appId)
            }
        } catch (e: IOException) {
            Log.i(TAG, "could not switch ${device.name} back to $appId: ${e.message}")
        }
    }

    /**
     * Has an LG TV play a stream itself: the web receiver's media mode gets
     * the URL (spec-free: no Kastio session, the TV fetches the stream).
     */
    suspend fun launchMedia(context: Context, device: Device, url: String, onPrompt: () -> Unit) =
        withContext(Dispatchers.IO) {
            if (device.kind != DeviceKind.LG_TV) throw LaunchException(context.getString(R.string.share_needs_tv))
            SsapClient.connect(Discovery.networkFor(context, device.host), device.host).use { tv ->
                val key = tv.register(device.ssapKey, onPrompt)
                if (key != device.ssapKey) Devices.saveSsapKey(context, device.id, key)
                tv.launch(Ssap.WEB_RECEIVER, JSONObject().put("media", url))
                Log.i(TAG, "sent a stream to ${device.name}")
            }
        }

    private suspend fun launchOnTv(context: Context, device: Device, launchParams: String, onPrompt: () -> Unit): Launched {
        val params = try {
            JSONObject(launchParams)
        } catch (e: JSONException) {
            throw LaunchException("bad launch parameters: ${e.message}")
        }
        SsapClient.connect(Discovery.networkFor(context, device.host), device.host).use { tv ->
            val key = tv.register(device.ssapKey, onPrompt)
            if (key != device.ssapKey) Devices.saveSsapKey(context, device.id, key)
            val receiver = tv.receiverId()
                ?: throw LaunchException(context.getString(R.string.receiver_not_installed, device.name))
            val previous = tv.foregroundApp()
            tv.launch(receiver, params)
            Log.i(TAG, "launched $receiver on ${device.name}; was showing $previous")
            return Launched(device.copy(ssapKey = key), previous)
        }
    }

    /** A Kastio sink takes the launch parameters by POST to `launch` beside its description. */
    private fun postLaunch(context: Context, device: Device, launchParams: String) {
        val url = URL(URL(device.location), "launch")
        val connection = Discovery.open(Discovery.networkFor(context, device.host), url)
        try {
            connection.requestMethod = "POST"
            connection.doOutput = true
            connection.setRequestProperty("Content-Type", "application/json")
            val body = launchParams.toByteArray(Charsets.UTF_8)
            connection.setFixedLengthStreamingMode(body.size)
            connection.outputStream.use { it.write(body) }
            if (connection.responseCode != HttpURLConnection.HTTP_OK) {
                throw LaunchException("${device.name} refused the launch (HTTP ${connection.responseCode})")
            }
        } finally {
            connection.disconnect()
        }
    }
}
