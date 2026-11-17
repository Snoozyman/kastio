// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.intPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.flow.first

/**
 * Debug builds only: lets a test rig reach a TV from behind NAT, as in the
 * emulator. Set by `DebugReceiver`, which exists only in the debug source set;
 * release builds never read these values.
 */
object DebugOverrides {
    /** Saved devices added by IP address carry this id prefix. */
    const val MANUAL_PREFIX = "manual:"

    private val ADVERTISE_HOST = stringPreferencesKey("debug_advertise_host")
    private val LISTEN_PORT = intPreferencesKey("debug_listen_port")
    private val LIMIT_SECONDS = intPreferencesKey("debug_limit_seconds")

    /** The free session limit, shortened for tests; the real one otherwise. */
    suspend fun freeSession(context: Context): Duration {
        if (!BuildConfig.DEBUG) return SessionLimit.FREE_SESSION
        val seconds = context.settingsStore.data.first()[LIMIT_SECONDS] ?: return SessionLimit.FREE_SESSION
        return seconds.seconds
    }

    suspend fun setFreeSession(context: Context, seconds: Int) {
        context.settingsStore.edit { prefs ->
            if (seconds <= 0) prefs.remove(LIMIT_SECONDS) else prefs[LIMIT_SECONDS] = seconds
        }
    }

    /** The host to put in the connect URI instead of the phone's own, and the port to listen on. */
    data class Advertise(val host: String?, val port: Int)

    suspend fun advertise(context: Context): Advertise {
        if (!BuildConfig.DEBUG) return Advertise(null, 0)
        val prefs = context.settingsStore.data.first()
        return Advertise(prefs[ADVERTISE_HOST], prefs[LISTEN_PORT] ?: 0)
    }

    suspend fun setAdvertise(context: Context, host: String?, port: Int) {
        context.settingsStore.edit { prefs ->
            if (host.isNullOrEmpty()) prefs.remove(ADVERTISE_HOST) else prefs[ADVERTISE_HOST] = host
            if (port <= 0) prefs.remove(LISTEN_PORT) else prefs[LISTEN_PORT] = port
        }
    }

    /** A TV entered by address, for networks where discovery cannot reach it. */
    fun manualTv(host: String): Device = Device(
        id = MANUAL_PREFIX + host,
        kind = DeviceKind.LG_TV,
        name = "TV at $host",
        model = null,
        host = host,
        location = "http://$host/",
    )

    /** A Kastio sink entered by its description URL, e.g. a test sink seen from an emulator. */
    fun manualSink(location: String): Device = Device(
        id = MANUAL_PREFIX + location,
        kind = DeviceKind.KASTIO_SINK,
        name = "Sink at $location",
        model = null,
        host = java.net.URI(location).host ?: location,
        location = location,
    )

    /** Debug builds fall back to a manual device's saved address when discovery finds nothing. */
    fun fallback(saved: Device): Device? =
        saved.takeIf { BuildConfig.DEBUG && it.id.startsWith(MANUAL_PREFIX) }
}
