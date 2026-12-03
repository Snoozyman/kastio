// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context

/** Google Play updates the play build; it never asks anywhere else. */
internal fun createUpdates(): Updates = PlayUpdates

private object PlayUpdates : Updates {
    override val checks = false

    override suspend fun newer(context: Context): Release? = null
}
