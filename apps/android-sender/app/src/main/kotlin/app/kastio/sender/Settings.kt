// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import androidx.preference.PreferenceDataStore
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking

/** Settings and, later, saved TVs live in DataStore. */
val Context.settingsStore: DataStore<Preferences> by preferencesDataStore(name = "settings")

/** Capture size. The phone always captures a fixed landscape frame. */
enum class Quality(val key: String, val width: Int, val height: Int) {
    AUTO("auto", 1920, 1080),
    P1080("1080p", 1920, 1080),
    P720("720p", 1280, 720);

    companion object {
        fun of(key: String?): Quality = entries.firstOrNull { it.key == key } ?: AUTO
    }
}

data class CastSettings(val quality: Quality, val audio: Boolean, val phoneSound: Boolean, val fillTv: Boolean)

object SettingsKeys {
    val QUALITY = stringPreferencesKey("quality")
    val AUDIO = booleanPreferencesKey("audio")
    val PHONE_SOUND = booleanPreferencesKey("phone_sound")
    val FILL_TV = booleanPreferencesKey("fill_tv")
}

suspend fun Context.loadSettings(): CastSettings {
    val prefs = settingsStore.data.first()
    return CastSettings(
        quality = Quality.of(prefs[SettingsKeys.QUALITY]),
        audio = prefs[SettingsKeys.AUDIO] ?: true,
        phoneSound = prefs[SettingsKeys.PHONE_SOUND] ?: false,
        fillTv = prefs[SettingsKeys.FILL_TV] ?: true,
    )
}

/** Lets the preference screen read and write DataStore. The values are tiny. */
class DataStorePreferences(private val store: DataStore<Preferences>) : PreferenceDataStore() {
    override fun getString(key: String, defValue: String?): String? =
        runBlocking { store.data.first()[stringPreferencesKey(key)] } ?: defValue

    override fun putString(key: String, value: String?) {
        runBlocking {
            store.edit { prefs ->
                if (value == null) prefs.remove(stringPreferencesKey(key)) else prefs[stringPreferencesKey(key)] = value
            }
        }
    }

    override fun getBoolean(key: String, defValue: Boolean): Boolean =
        runBlocking { store.data.first()[booleanPreferencesKey(key)] } ?: defValue

    override fun putBoolean(key: String, value: Boolean) {
        runBlocking { store.edit { it[booleanPreferencesKey(key)] = value } }
    }
}
