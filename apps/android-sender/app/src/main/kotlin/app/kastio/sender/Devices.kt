// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import org.json.JSONException
import org.json.JSONObject

/** The device the tile casts to. Its address is refreshed by discovery at each cast. */
object Devices {
    private val SAVED = stringPreferencesKey("device")

    fun saved(context: Context): Flow<Device?> = context.settingsStore.data.map { decode(it[SAVED]) }

    suspend fun load(context: Context): Device? = saved(context).first()

    suspend fun save(context: Context, device: Device?) {
        context.settingsStore.edit { prefs ->
            if (device == null) prefs.remove(SAVED) else prefs[SAVED] = encode(device)
        }
        CastWidget.refresh(context)
    }

    /** Remembers the TV's SSAP client key, if [id] is still the saved device. */
    suspend fun saveSsapKey(context: Context, id: String, key: String) {
        val device = load(context)?.takeIf { it.id == id } ?: return
        save(context, device.copy(ssapKey = key))
    }

    /** Keeps a name the user gave, when the same device is picked again. */
    suspend fun rename(context: Context, name: String) {
        val device = load(context) ?: return
        save(context, device.copy(name = name.trim().take(64).ifEmpty { device.name }))
    }

    fun encode(device: Device): String = JSONObject()
        .put("id", device.id)
        .put("kind", device.kind.name)
        .put("name", device.name)
        .put("model", device.model)
        .put("host", device.host)
        .put("location", device.location)
        .put("ssapKey", device.ssapKey)
        .toString()

    fun decode(json: String?): Device? {
        if (json == null) return null
        return try {
            val o = JSONObject(json)
            Device(
                id = o.getString("id"),
                kind = DeviceKind.valueOf(o.getString("kind")),
                name = o.getString("name"),
                model = o.optString("model").takeIf { it.isNotEmpty() },
                host = o.getString("host"),
                location = o.getString("location"),
                ssapKey = o.optString("ssapKey").takeIf { it.isNotEmpty() },
            )
        } catch (_: JSONException) {
            null
        } catch (_: IllegalArgumentException) {
            null
        }
    }
}
