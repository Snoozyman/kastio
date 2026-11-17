// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.app.Activity
import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/** The Google Play build: casts are limited until the unlock is bought. */
internal fun createStore(context: Context): Store = PlayStore(context)

private class PlayStore(@Suppress("unused") private val context: Context) : Store {
    override val sellsUnlock = true
    override val unlocked: StateFlow<Boolean> = MutableStateFlow(false)
    override val price: StateFlow<String?> = MutableStateFlow(null)

    override fun buy(activity: Activity) = Unit

    override fun restore() = Unit
}
