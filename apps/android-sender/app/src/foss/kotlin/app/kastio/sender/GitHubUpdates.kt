// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import androidx.core.content.edit
import androidx.datastore.preferences.core.booleanPreferencesKey
import java.net.HttpURLConnection
import java.net.URL
import kotlin.time.Duration.Companion.days
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withContext

/** Builds from source ask GitHub for the latest release. */
internal fun createUpdates(): Updates = GitHubUpdates

private object GitHubUpdates : Updates {
    private val CHECK_UPDATES = booleanPreferencesKey("check_updates")

    override val checks = true

    override suspend fun newer(context: Context): Release? {
        val on = context.settingsStore.data.first()[CHECK_UPDATES] ?: true
        if (!on) return null
        val prefs = context.getSharedPreferences("updates", Context.MODE_PRIVATE)
        val now = System.currentTimeMillis() / 1000
        val last = prefs.getLong("checked", -1).takeIf { it >= 0 }
        var latest = prefs.getString("latest", null)
        if (ReleaseCheck.due(last, now)) {
            prefs.edit { putLong("checked", now) }
            ReleaseCheck.latest()?.let { found ->
                latest = found
                prefs.edit { putString("latest", found) }
            }
        }
        return ReleaseCheck.offer(BuildConfig.VERSION_NAME, latest)
    }
}

/** The GitHub side of the update check, kept free of Android types for tests. */
internal object ReleaseCheck {
    const val RELEASES = "https://github.com/Snoozyman/kastio/releases"
    private val CHECK_EVERY = 1.days
    private val TIMEOUT = 15.seconds

    /** `major.minor.patch` from `1.2.3`, `v1.2.3` or a build name like `1.2.3-foss`. */
    fun parse(text: String): Triple<Int, Int, Int>? {
        val core = text.removePrefix("v").removeSuffix("-foss")
        val parts = core.split('.')
        if (parts.size != 3 || parts.any { p -> p.isEmpty() || !p.all { it in '0'..'9' } || p.length > 6 }) return null
        return Triple(parts[0].toInt(), parts[1].toInt(), parts[2].toInt())
    }

    fun newer(a: Triple<Int, Int, Int>, b: Triple<Int, Int, Int>): Boolean =
        compareValuesBy(a, b, { it.first }, { it.second }, { it.third }) > 0

    /** The release to offer: [latest] when it is newer than [current]. */
    fun offer(current: String, latest: String?): Release? {
        val have = parse(current) ?: return null
        val found = latest?.let(::parse) ?: return null
        if (!newer(found, have)) return null
        val version = "${found.first}.${found.second}.${found.third}"
        return Release(version, "$RELEASES/tag/v$version")
    }

    /** Whether a check is due, given the last one (Unix seconds); a clock set back counts as due. */
    fun due(last: Long?, now: Long): Boolean =
        last == null || last > now || now - last >= CHECK_EVERY.inWholeSeconds

    /** The tag a latest-release redirect points to, or null for anything else. */
    fun tagFromRedirect(status: Int, location: String?): String? {
        if (status !in setOf(301, 302, 303, 307, 308) || location == null) return null
        val tag = location.substringAfter("/releases/tag/", "").substringBefore('?').substringBefore('#')
        return tag.takeIf { parse(it) != null }
    }

    /** Asks GitHub for the latest release's tag; null when that fails. */
    suspend fun latest(): String? = withContext(Dispatchers.IO) {
        runCatching {
            val connection = URL("$RELEASES/latest").openConnection() as HttpURLConnection
            try {
                connection.requestMethod = "HEAD"
                connection.instanceFollowRedirects = false
                connection.connectTimeout = TIMEOUT.inWholeMilliseconds.toInt()
                connection.readTimeout = TIMEOUT.inWholeMilliseconds.toInt()
                connection.setRequestProperty("User-Agent", "kastio-android/${BuildConfig.VERSION_NAME}")
                tagFromRedirect(connection.responseCode, connection.getHeaderField("Location"))
            } finally {
                connection.disconnect()
            }
        }.getOrNull()
    }
}
