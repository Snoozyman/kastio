// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context

/** A newer release and the page to get it from. */
data class Release(val version: String, val page: String)

/**
 * Whether and how the build looks for a newer release. Each flavour provides
 * `createUpdates` in its own source set: Google Play updates the play build
 * itself, and the foss build asks GitHub at most once a day.
 */
interface Updates {
    /** False where the store updates the app: the update switch is hidden. */
    val checks: Boolean

    /** The newer release, if one is known or a due check finds one. Does network I/O. */
    suspend fun newer(context: Context): Release?

    companion object {
        fun get(): Updates = createUpdates()
    }
}
