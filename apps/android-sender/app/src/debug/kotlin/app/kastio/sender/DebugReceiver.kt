// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import kotlinx.coroutines.runBlocking

/**
 * Debug builds only. Test rigs set up the app from adb:
 *
 * ```
 * adb shell am broadcast -n app.kastio.sender/.DebugReceiver --es tv 192.168.0.120
 * adb shell am broadcast -n app.kastio.sender/.DebugReceiver --es advertise 192.168.0.113 --ei port 47010
 * adb shell am broadcast -n app.kastio.sender/.DebugReceiver --es sink http://10.0.2.2:8080/description.xml
 * adb shell am broadcast -n app.kastio.sender/.DebugReceiver --ei limit 90
 * adb shell am broadcast -n app.kastio.sender/.DebugReceiver --ez clear true
 * ```
 *
 * `tv` saves an LG TV by address (discovery is skipped when it finds
 * nothing); `sink` saves a Kastio sink by its description URL. `advertise` and `port` make the phone listen on `port` and tell
 * the TV to dial `advertise:port`, for a relay on the host in front of an
 * emulator. `limit` shortens the free session limit to that many seconds.
 */
class DebugReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        runBlocking {
            if (intent.getBooleanExtra("clear", false)) {
                DebugOverrides.setAdvertise(context, null, 0)
                DebugOverrides.setFreeSession(context, 0)
                Log.i(TAG, "debug: overrides cleared")
            }
            intent.getStringExtra("tv")?.let { host ->
                Devices.save(context, DebugOverrides.manualTv(host))
                Log.i(TAG, "debug: saved TV at $host")
            }
            intent.getStringExtra("sink")?.let { location ->
                Devices.save(context, DebugOverrides.manualSink(location))
                Log.i(TAG, "debug: saved sink at $location")
            }
            if (intent.hasExtra("limit")) {
                val seconds = intent.getIntExtra("limit", 0)
                DebugOverrides.setFreeSession(context, seconds)
                Log.i(TAG, "debug: free session limit ${seconds}s")
            }
            intent.getStringExtra("advertise")?.let { host ->
                val port = intent.getIntExtra("port", 0)
                DebugOverrides.setAdvertise(context, host, port)
                Log.i(TAG, "debug: advertising $host:$port")
            }
        }
    }

    private companion object {
        const val TAG = "Kastio"
    }
}
