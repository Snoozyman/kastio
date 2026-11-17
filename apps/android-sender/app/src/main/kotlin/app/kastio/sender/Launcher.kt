// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Starts the receiver on a discovered device and hands it the launch parameters. */
object Launcher {
    class LaunchException(message: String) : IOException(message)

    /** What a launch did. */
    enum class Result {
        /** The device took the launch parameters and will dial the phone. */
        LAUNCHED,

        /** This kind of device cannot be launched yet; start its receiver by hand. */
        MANUAL,
    }

    suspend fun launch(context: Context, device: Device, launchParams: String): Result = when (device.kind) {
        DeviceKind.KASTIO_SINK -> {
            postLaunch(context, device, launchParams)
            Result.LAUNCHED
        }
        // SSAP launch on LG TVs is the next step of phase 5.
        DeviceKind.LG_TV -> Result.MANUAL
    }

    /** A Kastio sink takes the launch parameters by POST to `launch` beside its description. */
    private suspend fun postLaunch(context: Context, device: Device, launchParams: String) = withContext(Dispatchers.IO) {
        val url = URL(URL(device.location), "launch")
        val connection = Discovery.open(Discovery.wifiNetwork(context), url)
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
